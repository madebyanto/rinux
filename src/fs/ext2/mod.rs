pub mod bitmap;
pub mod dir;
pub mod inode;
pub mod layout;
pub mod structs;

pub use dir::parse_dir_entry;
pub use inode::{block_path, BlockPath};
pub use structs::{GroupDescriptor, Superblock};

use super::vfs::{
    DirCursor, DirEntry, FileSystem, FileType, NodeId, Stat, VfsError, O_ACCMODE, O_CREAT,
    O_EXCL, O_RDONLY, O_TRUNC,
};
use ::alloc::string::String;
use ::alloc::vec;
use ::alloc::vec::Vec;
use bitmap::Bitmap;
use dir::{
    init_dot_dotdot_block, init_empty_dir_block, insert_dir_entry, remove_dir_entry,
    rename_dir_entry_in_place,
};
use inode::{read_pointer, write_pointer};
use structs::{
    parse_inode, Inode, EXT2_INDEX_FL, GROUP_DESCRIPTOR_SIZE, SUPERBLOCK_OFFSET,
    SUPERBLOCK_SIZE, VALID_FS,
};

pub const MAX_PATH: usize = 256;
const CACHE_ENTRIES: usize = 16;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;
const S_IFLNK: u16 = 0xA000;
const S_IFSOCK: u16 = 0xC000;
const EXT2_FT_REG_FILE: u8 = 1;
const EXT2_FT_DIR: u8 = 2;
const EXT2_FT_SOCK: u8 = 6;
const EXT2_FT_SYMLINK: u8 = 7;
const FAST_SYMLINK_MAX: usize = 60;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ext2Error {
    Device,
    ReadOnly,
    NoSpace,
    FileTooLarge,
    Unsupported,
    AlreadyExists,
    BadMagic(u16),
    BadSuperblock,
    UnsupportedFeature {
        compat: u32,
        incompat: u32,
        ro_compat: u32,
    },
    UnsupportedBlockSize(u32),
    UnsupportedInodeSize(u16),
    UnsupportedInode,
    OutOfBounds,
    InodeOutOfRange(u32),
    NotFound,
    NotDirectory,
    NotFile,
    NotEmpty,
    Busy,
    InvalidArgument,
    CorruptDirectory,
    CorruptInode,
    InvalidBlock,
    InvalidPath,
    Permission,
}

impl core::fmt::Display for Ext2Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Ext2Error::Device => write!(formatter, "block device error"),
            Ext2Error::ReadOnly => write!(formatter, "filesystem is mounted read-only"),
            Ext2Error::NoSpace => write!(formatter, "no space left on device"),
            Ext2Error::FileTooLarge => write!(formatter, "file too large"),
            Ext2Error::Unsupported => write!(formatter, "unsupported operation"),
            Ext2Error::AlreadyExists => write!(formatter, "file exists"),
            Ext2Error::BadMagic(magic) => write!(formatter, "bad ext2 magic {:#x}", magic),
            Ext2Error::BadSuperblock => write!(formatter, "invalid ext2 superblock"),
            Ext2Error::UnsupportedFeature {
                compat,
                incompat,
                ro_compat,
            } => write!(
                formatter,
                "unsupported ext2 features compat={:#x} incompat={:#x} ro_compat={:#x}",
                compat, incompat, ro_compat
            ),
            Ext2Error::UnsupportedBlockSize(log) => {
                write!(formatter, "unsupported ext2 block-size log {}", log)
            }
            Ext2Error::UnsupportedInodeSize(size) => {
                write!(formatter, "unsupported ext2 inode size {}", size)
            }
            Ext2Error::UnsupportedInode => write!(formatter, "unsupported ext2 inode feature"),
            Ext2Error::OutOfBounds => write!(formatter, "ext2 block out of bounds"),
            Ext2Error::InodeOutOfRange(node) => {
                write!(formatter, "ext2 inode {} out of range", node)
            }
            Ext2Error::NotFound => write!(formatter, "not found"),
            Ext2Error::NotDirectory => write!(formatter, "not a directory"),
            Ext2Error::NotFile => write!(formatter, "not a regular file"),
            Ext2Error::NotEmpty => write!(formatter, "directory not empty"),
            Ext2Error::Busy => write!(formatter, "resource busy"),
            Ext2Error::InvalidArgument => write!(formatter, "invalid argument"),
            Ext2Error::CorruptDirectory => write!(formatter, "corrupt ext2 directory"),
            Ext2Error::CorruptInode => write!(formatter, "corrupt ext2 inode"),
            Ext2Error::InvalidBlock => write!(formatter, "invalid ext2 file block"),
            Ext2Error::InvalidPath => write!(formatter, "invalid path"),
            Ext2Error::Permission => write!(formatter, "operation not permitted"),
        }
    }
}

impl From<Ext2Error> for VfsError {
    fn from(error: Ext2Error) -> Self {
        match error {
            Ext2Error::Device => VfsError::Device,
            Ext2Error::ReadOnly => VfsError::ReadOnly,
            Ext2Error::NoSpace => VfsError::NoSpace,
            Ext2Error::FileTooLarge => VfsError::FileTooLarge,
            Ext2Error::Unsupported => VfsError::Unsupported,
            Ext2Error::AlreadyExists => VfsError::AlreadyExists,
            Ext2Error::NotFound => VfsError::NotFound,
            Ext2Error::NotDirectory => VfsError::NotDirectory,
            Ext2Error::NotFile => VfsError::NotFile,
            Ext2Error::NotEmpty => VfsError::NotEmpty,
            Ext2Error::Busy => VfsError::Busy,
            Ext2Error::InvalidArgument => VfsError::InvalidArgument,
            Ext2Error::InvalidPath => VfsError::InvalidPath,
            Ext2Error::Permission => VfsError::Permission,
            Ext2Error::UnsupportedFeature { .. }
            | Ext2Error::UnsupportedBlockSize(_)
            | Ext2Error::UnsupportedInodeSize(_)
            | Ext2Error::UnsupportedInode => VfsError::Unsupported,
            _ => VfsError::Corrupt,
        }
    }
}

pub trait BlockDevice {
    fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), Ext2Error>;

    /// Write a block-aligned buffer. Devices that cannot be written default to
    /// `ReadOnly`, which keeps the existing read-only host test device simple.
    fn write_at(&mut self, _offset: u64, _buffer: &[u8]) -> Result<(), Ext2Error> {
        Err(Ext2Error::ReadOnly)
    }

    /// Flush any device-side write cache.
    #[allow(dead_code)]
    fn flush(&mut self) -> Result<(), Ext2Error> {
        Ok(())
    }
}

pub type Clock = fn() -> u32;

#[cfg(target_os = "none")]
fn default_clock() -> u32 {
    (crate::arch::x86_64::pit::uptime_ms() / 1000) as u32
}

#[cfg(not(target_os = "none"))]
fn default_clock() -> u32 {
    0
}

struct CacheEntry {
    block: u64,
    valid: bool,
    data: Vec<u8>,
}

struct BlockCache {
    entries: [CacheEntry; CACHE_ENTRIES],
    next: usize,
    hits: u64,
    misses: u64,
}

impl BlockCache {
    fn new(block_size: usize) -> Self {
        Self {
            entries: core::array::from_fn(|_| CacheEntry {
                block: 0,
                valid: false,
                data: vec![0u8; block_size],
            }),
            next: 0,
            hits: 0,
            misses: 0,
        }
    }

    fn get<D: BlockDevice>(
        &mut self,
        device: &mut D,
        block: u64,
        block_size: usize,
    ) -> Result<&[u8], Ext2Error> {
        let mut found = None;
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.valid && entry.block == block {
                found = Some(index);
                break;
            }
        }
        if let Some(index) = found {
            self.hits += 1;
            return Ok(&self.entries[index].data);
        }
        let index = self.next;
        self.next = (index + 1) % CACHE_ENTRIES;
        self.misses += 1;
        let entry = &mut self.entries[index];
        device.read_at(block * block_size as u64, &mut entry.data)?;
        entry.block = block;
        entry.valid = true;
        Ok(&entry.data)
    }

    fn read_vec<D: BlockDevice>(
        &mut self,
        device: &mut D,
        block: u64,
        block_size: usize,
    ) -> Result<Vec<u8>, Ext2Error> {
        Ok(self.get(device, block, block_size)?.to_vec())
    }

    fn write<D: BlockDevice>(
        &mut self,
        device: &mut D,
        block: u64,
        block_size: usize,
        data: &[u8],
    ) -> Result<(), Ext2Error> {
        if data.len() != block_size {
            return Err(Ext2Error::InvalidBlock);
        }
        device.write_at(block * block_size as u64, data)?;
        for entry in self.entries.iter_mut() {
            if entry.valid && entry.block == block {
                entry.data.copy_from_slice(data);
                return Ok(());
            }
        }
        let index = self.next;
        self.next = (index + 1) % CACHE_ENTRIES;
        let entry = &mut self.entries[index];
        entry.data.copy_from_slice(data);
        entry.block = block;
        entry.valid = true;
        Ok(())
    }

    #[allow(dead_code)]
    fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }
}

/// A block allocated while resolving a logical block, recorded so a failed
/// allocation can undo every pointer and free the block again.
enum Allocation {
    /// Pointer lives in the inode's `i_block` array at the given index.
    Inode(usize, u32),
    /// Pointer lives in an indirect block at `(block, index)`.
    Parent(u32, usize, u32),
}

pub struct Ext2<D: BlockDevice> {
    device: D,
    superblock: Superblock,
    groups: Vec<GroupDescriptor>,
    cache: BlockCache,
    has_filetype: bool,
    read_only: bool,
    clock: Clock,
}

#[allow(dead_code)]
impl<D: BlockDevice> Ext2<D> {
    /// Mount read-only. Kept as the default for existing callers.
    pub fn mount(device: D) -> Result<Self, Ext2Error> {
        Self::mount_with(device, true, default_clock)
    }

    /// Mount read-write. The kernel uses this path.
    pub fn mount_rw(device: D) -> Result<Self, Ext2Error> {
        Self::mount_with(device, false, default_clock)
    }

    /// Read-write mount with an injected clock, used by host tests.
    pub fn mount_rw_with_clock(device: D, clock: Clock) -> Result<Self, Ext2Error> {
        Self::mount_with(device, false, clock)
    }

    fn mount_with(mut device: D, read_only: bool, clock: Clock) -> Result<Self, Ext2Error> {
        let mut raw_superblock = [0u8; SUPERBLOCK_SIZE];
        device.read_at(SUPERBLOCK_OFFSET, &mut raw_superblock)?;
        let superblock = Superblock::parse(&raw_superblock)?;
        let mut cache = BlockCache::new(superblock.block_size());
        let groups = read_groups(&mut device, &mut cache, &superblock)?;
        let has_filetype = superblock.has_filetype();
        let mut filesystem = Self {
            device,
            superblock,
            groups,
            cache,
            has_filetype,
            read_only,
            clock,
        };
        let root = filesystem.read_inode(2)?;
        if !root.is_dir() {
            return Err(Ext2Error::CorruptInode);
        }
        if !read_only {
            // Mark the filesystem dirty while it is mounted. `sync` restores
            // VALID_FS once all metadata has been written back.
            filesystem.superblock.set_state(0);
            filesystem.write_superblock()?;
        }
        Ok(filesystem)
    }

    pub fn superblock(&self) -> &Superblock {
        &self.superblock
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn device(&self) -> &D {
        &self.device
    }

    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    pub fn into_device(self) -> D {
        self.device
    }

    pub fn groups_count(&self) -> usize {
        self.groups.len()
    }

    pub fn group_descriptor(&self, group: usize) -> Option<&GroupDescriptor> {
        self.groups.get(group)
    }

    #[allow(dead_code)]
    pub fn cache_stats(&self) -> (u64, u64) {
        self.cache.stats()
    }

    /// Allocate one block, preferring `preferred_group` and falling back to a
    /// scan of the other groups. The returned block is not zeroed.
    pub fn allocate_block(&mut self, preferred_group: usize) -> Result<u32, Ext2Error> {
        self.require_writable()?;
        let group_count = self.groups.len();
        if group_count == 0 {
            return Err(Ext2Error::NoSpace);
        }
        let start = preferred_group.min(group_count - 1);
        for offset in 0..group_count {
            let group = (start + offset) % group_count;
            let valid = layout::blocks_in_group(&self.superblock, group as u32);
            if valid == 0 || self.groups[group].free_blocks_count == 0 {
                continue;
            }
            let block_bitmap = self.groups[group].block_bitmap;
            let mut bitmap = Bitmap::from_bytes(self.read_block_vec(block_bitmap as u64)?);
            let Some(bit) = bitmap.first_free(valid, 0) else {
                if self.groups[group].free_blocks_count != 0 {
                    self.groups[group].set_free_blocks_count(0);
                    self.write_group(group)?;
                }
                continue;
            };
            bitmap.set(bit);
            self.write_block(block_bitmap as u64, bitmap.as_bytes())?;
            let free = self.groups[group].free_blocks_count.saturating_sub(1);
            self.groups[group].set_free_blocks_count(free);
            let total = self.superblock.free_blocks_count().saturating_sub(1);
            self.superblock.set_free_blocks_count(total);
            self.write_group(group)?;
            self.write_superblock()?;
            return layout::block_number(&self.superblock, group as u32, bit)
                .ok_or(Ext2Error::CorruptInode);
        }
        Err(Ext2Error::NoSpace)
    }

    /// Free a block previously returned by [`Self::allocate_block`].
    pub fn free_block(&mut self, block: u32) -> Result<(), Ext2Error> {
        self.require_writable()?;
        let (group, bit) =
            layout::block_location(&self.superblock, block).ok_or(Ext2Error::InvalidBlock)?;
        let group = group as usize;
        let block_bitmap = self
            .groups
            .get(group)
            .ok_or(Ext2Error::CorruptInode)?
            .block_bitmap;
        let mut bitmap = Bitmap::from_bytes(self.read_block_vec(block_bitmap as u64)?);
        if !bitmap.is_set(bit) {
            return Err(Ext2Error::InvalidBlock);
        }
        bitmap.clear(bit);
        self.write_block(block_bitmap as u64, bitmap.as_bytes())?;
        let valid = layout::blocks_in_group(&self.superblock, group as u32);
        let free = self.groups[group]
            .free_blocks_count
            .saturating_add(1)
            .min(valid.min(u16::MAX as u32) as u16);
        self.groups[group].set_free_blocks_count(free);
        let total = self
            .superblock
            .free_blocks_count()
            .saturating_add(1)
            .min(self.superblock.blocks_count());
        self.superblock.set_free_blocks_count(total);
        self.write_group(group)?;
        self.write_superblock()?;
        Ok(())
    }

    /// Allocate one inode. The inode is not initialised; callers write its
    /// mode, link count and block pointers before making it reachable.
    pub fn allocate_inode(
        &mut self,
        preferred_group: usize,
        is_dir: bool,
    ) -> Result<u32, Ext2Error> {
        self.require_writable()?;
        let group_count = self.groups.len();
        if group_count == 0 {
            return Err(Ext2Error::NoSpace);
        }
        let start = preferred_group.min(group_count - 1);
        for offset in 0..group_count {
            let group = (start + offset) % group_count;
            let valid = layout::inodes_in_group(&self.superblock, group as u32);
            if valid == 0 || self.groups[group].free_inodes_count == 0 {
                continue;
            }
            let inode_bitmap = self.groups[group].inode_bitmap;
            let mut bitmap = Bitmap::from_bytes(self.read_block_vec(inode_bitmap as u64)?);
            let min_bit = layout::first_inode_bit(&self.superblock, group as u32);
            let Some(bit) = bitmap.first_free(valid, min_bit) else {
                if self.groups[group].free_inodes_count != 0 {
                    self.groups[group].set_free_inodes_count(0);
                    self.write_group(group)?;
                }
                continue;
            };
            bitmap.set(bit);
            self.write_block(inode_bitmap as u64, bitmap.as_bytes())?;
            let free = self.groups[group].free_inodes_count.saturating_sub(1);
            self.groups[group].set_free_inodes_count(free);
            if is_dir {
                let used = self.groups[group].used_dirs_count.saturating_add(1);
                self.groups[group].set_used_dirs_count(used);
            }
            let total = self.superblock.free_inodes_count().saturating_sub(1);
            self.superblock.set_free_inodes_count(total);
            self.write_group(group)?;
            self.write_superblock()?;
            return layout::inode_number(&self.superblock, group as u32, bit)
                .ok_or(Ext2Error::CorruptInode);
        }
        Err(Ext2Error::NoSpace)
    }

    /// Free an inode previously returned by [`Self::allocate_inode`].
    pub fn free_inode(&mut self, inode: u32, is_dir: bool) -> Result<(), Ext2Error> {
        self.require_writable()?;
        if inode < self.superblock.first_ino().max(2) {
            return Err(Ext2Error::CorruptInode);
        }
        let (group, bit) =
            layout::inode_location(&self.superblock, inode).ok_or(Ext2Error::InodeOutOfRange(inode))?;
        let group = group as usize;
        let inode_bitmap = self
            .groups
            .get(group)
            .ok_or(Ext2Error::CorruptInode)?
            .inode_bitmap;
        let mut bitmap = Bitmap::from_bytes(self.read_block_vec(inode_bitmap as u64)?);
        if !bitmap.is_set(bit) {
            return Err(Ext2Error::CorruptInode);
        }
        bitmap.clear(bit);
        self.write_block(inode_bitmap as u64, bitmap.as_bytes())?;
        let valid = layout::inodes_in_group(&self.superblock, group as u32);
        let free = self.groups[group]
            .free_inodes_count
            .saturating_add(1)
            .min(valid.min(u16::MAX as u32) as u16);
        self.groups[group].set_free_inodes_count(free);
        if is_dir {
            let used = self.groups[group].used_dirs_count.saturating_sub(1);
            self.groups[group].set_used_dirs_count(used);
        }
        let total = self
            .superblock
            .free_inodes_count()
            .saturating_add(1)
            .min(self.superblock.inodes_count());
        self.superblock.set_free_inodes_count(total);
        self.write_group(group)?;
        self.write_superblock()?;
        Ok(())
    }

    pub fn is_block_allocated(&mut self, block: u32) -> Result<bool, Ext2Error> {
        let (group, bit) =
            layout::block_location(&self.superblock, block).ok_or(Ext2Error::InvalidBlock)?;
        let block_bitmap = self
            .groups
            .get(group as usize)
            .ok_or(Ext2Error::CorruptInode)?
            .block_bitmap;
        let bitmap = Bitmap::from_bytes(self.read_block_vec(block_bitmap as u64)?);
        Ok(bitmap.is_set(bit))
    }

    pub fn is_inode_allocated(&mut self, inode: u32) -> Result<bool, Ext2Error> {
        let (group, bit) =
            layout::inode_location(&self.superblock, inode).ok_or(Ext2Error::InodeOutOfRange(inode))?;
        let inode_bitmap = self
            .groups
            .get(group as usize)
            .ok_or(Ext2Error::CorruptInode)?
            .inode_bitmap;
        let bitmap = Bitmap::from_bytes(self.read_block_vec(inode_bitmap as u64)?);
        Ok(bitmap.is_set(bit))
    }

    /// Write dirty group descriptors, mark the superblock clean, and flush.
    pub fn sync(&mut self) -> Result<(), Ext2Error> {
        if self.read_only {
            return Ok(());
        }
        for group in 0..self.groups.len() {
            if self.groups[group].dirty {
                self.write_group(group)?;
            }
        }
        let now = self.now();
        self.superblock.set_wtime(now);
        self.superblock.set_state(VALID_FS);
        self.write_superblock()?;
        self.device.flush()
    }

    fn now(&self) -> u32 {
        (self.clock)()
    }

    fn require_writable(&self) -> Result<(), Ext2Error> {
        if self.read_only {
            Err(Ext2Error::ReadOnly)
        } else {
            Ok(())
        }
    }

    fn write_superblock(&mut self) -> Result<(), Ext2Error> {
        let block_size = self.superblock.block_size();
        let block = SUPERBLOCK_OFFSET / block_size as u64;
        let within = SUPERBLOCK_OFFSET as usize % block_size;
        let mut data = self.read_block_vec(block)?;
        if within + SUPERBLOCK_SIZE > data.len() {
            return Err(Ext2Error::BadSuperblock);
        }
        data[within..within + SUPERBLOCK_SIZE].copy_from_slice(self.superblock.raw());
        self.write_block(block, &data)
    }

    fn write_group(&mut self, group: usize) -> Result<(), Ext2Error> {
        let descriptor = *self
            .groups
            .get(group)
            .ok_or(Ext2Error::CorruptInode)?;
        if !descriptor.dirty {
            return Ok(());
        }
        let block_size = self.superblock.block_size();
        let table_block = (self.superblock.first_data_block() as u64) + 1;
        let offset = group * GROUP_DESCRIPTOR_SIZE;
        let block = table_block + (offset / block_size) as u64;
        let within = offset % block_size;
        let mut data = self.read_block_vec(block)?;
        if within + GROUP_DESCRIPTOR_SIZE > data.len() {
            return Err(Ext2Error::CorruptInode);
        }
        descriptor.write_into(&mut data[within..within + GROUP_DESCRIPTOR_SIZE]);
        self.write_block(block, &data)?;
        self.groups[group].dirty = false;
        Ok(())
    }

    pub fn lookup(&mut self, path: &str) -> Result<NodeId, Ext2Error> {
        if path.len() > MAX_PATH {
            return Err(Ext2Error::InvalidPath);
        }
        let mut current = self.read_inode(2)?;
        for component in path.split('/').filter(|component| !component.is_empty()) {
            if component == "." {
                continue;
            }
            if component == ".." {
                let node = self.find_entry(&current, "..")?;
                current = self.read_inode(node)?;
                continue;
            }
            if component.len() > 255 {
                return Err(Ext2Error::InvalidPath);
            }
            let node = self.find_entry(&current, component)?;
            current = self.read_inode(node)?;
        }
        Ok(current.number)
    }

    pub fn stat_inode(&mut self, node: NodeId) -> Result<Stat, Ext2Error> {
        let inode = self.read_inode(node)?;
        Ok(Stat {
            node,
            size: inode.size,
            mode: inode.mode,
            kind: inode.kind(),
            uid: inode.uid,
            gid: inode.gid,
        })
    }

    /// `i_links_count`, exposed so tests can check directory accounting.
    pub fn links_count(&mut self, node: NodeId) -> Result<u16, Ext2Error> {
        Ok(self.read_inode(node)?.links_count())
    }

    pub fn inode_times(&mut self, node: NodeId) -> Result<(u32, u32), Ext2Error> {
        let inode = self.read_inode(node)?;
        Ok((inode.atime(), inode.mtime()))
    }

    pub fn chmod_inode(&mut self, node: NodeId, mode: u16) -> Result<(), Ext2Error> {
        self.require_writable()?;
        let mut inode = self.read_inode(node)?;
        let file_type = inode.mode & 0xF000;
        inode.set_mode(file_type | (mode & 0o7777));
        inode.set_ctime(self.now());
        self.write_inode(&mut inode)?;
        self.device.flush()
    }

    pub fn chown_inode(
        &mut self,
        node: NodeId,
        uid: Option<u32>,
        gid: Option<u32>,
    ) -> Result<(), Ext2Error> {
        self.require_writable()?;
        let mut inode = self.read_inode(node)?;
        if let Some(uid) = uid {
            inode.set_uid(uid);
        }
        if let Some(gid) = gid {
            inode.set_gid(gid);
        }
        inode.set_ctime(self.now());
        self.write_inode(&mut inode)?;
        self.device.flush()
    }

    pub fn utimens_inode(
        &mut self,
        node: NodeId,
        atime: Option<u32>,
        mtime: Option<u32>,
    ) -> Result<(), Ext2Error> {
        self.require_writable()?;
        let mut inode = self.read_inode(node)?;
        if let Some(atime) = atime {
            inode.set_atime(atime);
        }
        if let Some(mtime) = mtime {
            inode.set_mtime(mtime);
        }
        self.write_inode(&mut inode)?;
        self.device.flush()
    }

    /// Resolve `path`, creating the final component when `O_CREAT` is set.
    pub fn open_flags(
        &mut self,
        path: &str,
        flags: u32,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, Ext2Error> {
        if path.len() > MAX_PATH {
            return Err(Ext2Error::InvalidPath);
        }
        match self.lookup(path) {
            Ok(node) => {
                let inode = self.read_inode(node)?;
                if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                    return Err(Ext2Error::AlreadyExists);
                }
                if inode.is_dir()
                    && (flags & (O_CREAT | O_TRUNC) != 0 || flags & O_ACCMODE != O_RDONLY)
                {
                    return Err(Ext2Error::NotFile);
                }
                if flags & O_TRUNC != 0 {
                    if inode.kind() != FileType::Regular {
                        return Err(Ext2Error::NotFile);
                    }
                    self.truncate_inode(node, 0)?;
                }
                Ok(node)
            }
            Err(Ext2Error::NotFound) => {
                if flags & O_CREAT == 0 {
                    return Err(Ext2Error::NotFound);
                }
                let (parent_path, name) = split_parent(path)?;
                let parent = self.lookup(parent_path)?;
                self.create_file(parent, name, mode, owner)
            }
            Err(error) => Err(error),
        }
    }

    /// Create a regular file in `parent`, failing if the name already exists.
    pub fn create_file(
        &mut self,
        parent: NodeId,
        name: &str,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, Ext2Error> {
        self.create_node(parent, name, S_IFREG | (mode & 0o7777), EXT2_FT_REG_FILE, owner)
    }

    pub fn create_socket(
        &mut self,
        path: &str,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, Ext2Error> {
        self.require_writable()?;
        if path.len() > MAX_PATH {
            return Err(Ext2Error::InvalidPath);
        }
        let (parent_path, name) = split_parent(path)?;
        let parent = self.lookup(parent_path)?;
        self.create_node(parent, name, S_IFSOCK | (mode & 0o7777), EXT2_FT_SOCK, owner)
    }

    fn create_node(
        &mut self,
        parent: NodeId,
        name: &str,
        mode: u16,
        file_type: u8,
        owner: (u32, u32),
    ) -> Result<NodeId, Ext2Error> {
        self.require_writable()?;
        let mut parent_inode = self.read_inode(parent)?;
        self.check_directory_mutable(&parent_inode)?;
        validate_name(name)?;
        match self.find_entry(&parent_inode, name) {
            Ok(_) => return Err(Ext2Error::AlreadyExists),
            Err(Ext2Error::NotFound) => {}
            Err(error) => return Err(error),
        }
        let group = layout::inode_location(&self.superblock, parent)
            .map(|(group, _)| group as usize)
            .unwrap_or(0);
        let child = self.allocate_inode(group, false)?;
        let mut inode = match Inode::empty(child, self.superblock.inode_size() as usize) {
            Ok(inode) => inode,
            Err(error) => {
                let _ = self.free_inode(child, false);
                return Err(error);
            }
        };
        inode.set_mode(mode);
        inode.set_uid(owner.0);
        inode.set_gid(owner.1);
        inode.set_links_count(1);
        let now = self.now();
        inode.set_atime(now);
        inode.set_mtime(now);
        inode.set_ctime(now);
        if let Err(error) = self.write_inode(&mut inode) {
            let _ = self.free_inode(child, false);
            return Err(error);
        }
        if let Err(error) = self.add_dir_entry(&mut parent_inode, name, child, file_type) {
            let _ = self.free_inode(child, false);
            return Err(error);
        }
        // One flush per created file: the inode, entry and bitmaps are durable
        // before the syscall returns.
        self.device.flush()?;
        Ok(child)
    }

    pub fn create_symlink(
        &mut self,
        path: &str,
        target: &str,
        owner: (u32, u32),
    ) -> Result<NodeId, Ext2Error> {
        self.require_writable()?;
        if path.len() > MAX_PATH || target.is_empty() || target.len() > 4095 {
            return Err(Ext2Error::InvalidPath);
        }
        let (parent_path, name) = split_parent(path)?;
        let parent = self.lookup(parent_path)?;
        let mut parent_inode = self.read_inode(parent)?;
        self.check_directory_mutable(&parent_inode)?;
        match self.find_entry(&parent_inode, name) {
            Ok(_) => return Err(Ext2Error::AlreadyExists),
            Err(Ext2Error::NotFound) => {}
            Err(e) => return Err(e),
        }
        let group = layout::inode_location(&self.superblock, parent)
            .map(|(g, _)| g as usize)
            .unwrap_or(0);
        let child = self.allocate_inode(group, false)?;
        let inode_size = self.superblock.inode_size() as usize;
        let mut inode = match Inode::empty(child, inode_size) {
            Ok(i) => i,
            Err(e) => {
                let _ = self.free_inode(child, false);
                return Err(e);
            }
        };
        inode.set_mode(S_IFLNK | 0o777);
        inode.set_uid(owner.0);
        inode.set_gid(owner.1);
        inode.set_links_count(1);
        let now = self.now();
        inode.set_atime(now);
        inode.set_mtime(now);
        inode.set_ctime(now);
        let target_bytes = target.as_bytes();
        let target_len = target_bytes.len();
        let fast = target_len < FAST_SYMLINK_MAX;
        if fast {
            for i in 0..15 {
                let start = i * 4;
                if start >= target_len {
                    break;
                }
                let end = (start + 4).min(target_len);
                let mut chunk = [0u8; 4];
                chunk[..end - start].copy_from_slice(&target_bytes[start..end]);
                inode.set_block(i, u32::from_le_bytes(chunk));
            }
            inode.set_size(target_len as u64, self.superblock.has_large_file())?;
        } else {
            let block_size = self.superblock.block_size();
            if target_len > block_size {
                let _ = self.free_inode(child, false);
                return Err(Ext2Error::FileTooLarge);
            }
            inode.set_size(target_len as u64, self.superblock.has_large_file())?;
            let block = match self.allocate_block(group) {
                Ok(b) => b,
                Err(e) => {
                    let _ = self.free_inode(child, false);
                    return Err(e);
                }
            };
            let mut data = vec![0u8; block_size];
            data[..target_len].copy_from_slice(target_bytes);
            if let Err(e) = self.write_block(block as u64, &data) {
                let _ = self.free_block(block);
                let _ = self.free_inode(child, false);
                return Err(e);
            }
            inode.set_block(0, block);
            inode.add_sectors(self.sectors_per_block());
        }
        if let Err(e) = self.write_inode(&mut inode) {
            if !fast {
                let b = inode.block(0);
                if b != 0 {
                    let _ = self.free_block(b);
                }
            }
            let _ = self.free_inode(child, false);
            return Err(e);
        }
        if let Err(e) = self.add_dir_entry(&mut parent_inode, name, child, EXT2_FT_SYMLINK) {
            if !fast {
                let b = inode.block(0);
                if b != 0 {
                    let _ = self.free_block(b);
                }
            }
            let _ = self.free_inode(child, false);
            return Err(e);
        }
        self.device.flush()?;
        Ok(child)
    }

    pub fn read_symlink(
        &mut self,
        node: NodeId,
        buf: &mut [u8],
    ) -> Result<usize, Ext2Error> {
        let inode = self.read_inode(node)?;
        if inode.kind() != FileType::Symlink {
            return Err(Ext2Error::InvalidArgument);
        }
        let target_len = inode.size as usize;
        if target_len == 0 {
            return Ok(0);
        }
        use structs::u32_at;
        let fast = u32_at(inode.raw(), 28) == 0;
        let n = target_len.min(buf.len());
        if fast {
            let mut raw_target = [0u8; 60];
            for i in 0..15 {
                let val = inode.block(i).to_le_bytes();
                raw_target[i * 4..(i + 1) * 4].copy_from_slice(&val);
            }
            buf[..n].copy_from_slice(&raw_target[..n]);
        } else {
            let disk_block = self.map_block(&inode, 0)?;
            if disk_block == 0 {
                return Err(Ext2Error::CorruptInode);
            }
            let data = self.read_block_vec(disk_block as u64)?;
            let available = data.len().min(target_len);
            let n2 = available.min(buf.len());
            buf[..n2].copy_from_slice(&data[..n2]);
            return Ok(n2);
        }
        Ok(n)
    }

    pub fn create_link(
        &mut self,
        oldpath: &str,
        newpath: &str,
    ) -> Result<(), Ext2Error> {
        self.require_writable()?;
        if oldpath.len() > MAX_PATH || newpath.len() > MAX_PATH {
            return Err(Ext2Error::InvalidPath);
        }
        let old_node = self.lookup(oldpath)?;
        let mut old_inode = self.read_inode(old_node)?;
        if old_inode.is_dir() {
            return Err(Ext2Error::Permission);
        }
        let (new_parent_path, new_name) = split_parent(newpath)?;
        let new_parent = self.lookup(new_parent_path)?;
        let mut new_parent_inode = self.read_inode(new_parent)?;
        self.check_directory_mutable(&new_parent_inode)?;
        match self.find_entry(&new_parent_inode, new_name) {
            Ok(_) => return Err(Ext2Error::AlreadyExists),
            Err(Ext2Error::NotFound) => {}
            Err(e) => return Err(e),
        }
        let links = old_inode.links_count().saturating_add(1);
        old_inode.set_links_count(links);
        let now = self.now();
        old_inode.set_ctime(now);
        self.write_inode(&mut old_inode)?;
        if let Err(e) =
            self.add_dir_entry(&mut new_parent_inode, new_name, old_node, inode_file_type(&old_inode))
        {
            let mut undo = self.read_inode(old_node)?;
            let links2 = undo.links_count().saturating_sub(1);
            undo.set_links_count(links2);
            let _ = self.write_inode(&mut undo);
            return Err(e);
        }
        self.device.flush()
    }

    /// Insert a directory entry, allocating a new directory block if needed.
    fn add_dir_entry(
        &mut self,
        dir: &mut Inode,
        name: &str,
        child: u32,
        file_type: u8,
    ) -> Result<(), Ext2Error> {
        self.require_writable()?;
        self.check_directory_mutable(dir)?;
        validate_name(name)?;
        if child == 0 || child > self.superblock.inodes_count() {
            return Err(Ext2Error::CorruptInode);
        }
        let block_size = self.superblock.block_size();
        let block_count = (dir.size + block_size as u64 - 1) / block_size as u64;
        for logical in 0..block_count {
            let disk = self.map_block(dir, logical)?;
            if disk == 0 {
                return Err(Ext2Error::CorruptDirectory);
            }
            let mut data = self.read_block_vec(disk as u64)?;
            if insert_dir_entry(&mut data, name.as_bytes(), child, file_type, self.has_filetype) {
                self.write_block(disk as u64, &data)?;
                return self.touch_inode(dir);
            }
        }
        let logical = block_count;
        let block = self.ensure_block(dir, logical)?;
        let mut data = self.read_block_vec(block as u64)?;
        init_empty_dir_block(&mut data);
        if !insert_dir_entry(&mut data, name.as_bytes(), child, file_type, self.has_filetype) {
            return Err(Ext2Error::CorruptDirectory);
        }
        self.write_block(block as u64, &data)?;
        let new_size = (logical + 1) * block_size as u64;
        if new_size > dir.size {
            dir.set_size(new_size, self.superblock.has_large_file())?;
        }
        self.touch_inode(dir)
    }

    fn touch_inode(&mut self, inode: &mut Inode) -> Result<(), Ext2Error> {
        let now = self.now();
        inode.set_mtime(now);
        inode.set_ctime(now);
        self.write_inode(inode)
    }

    fn check_directory_mutable(&self, inode: &Inode) -> Result<(), Ext2Error> {
        if !inode.is_dir() {
            return Err(Ext2Error::NotDirectory);
        }
        if inode.flags() & EXT2_INDEX_FL != 0 {
            return Err(Ext2Error::Unsupported);
        }
        Ok(())
    }

    /// Create a directory in `path`, adding its `.`/`..` block and a parent
    /// entry. A failed insertion rolls back the block, inode and group counts.
    pub fn mkdir(&mut self, path: &str, mode: u16, owner: (u32, u32)) -> Result<NodeId, Ext2Error> {
        self.require_writable()?;
        let (parent_path, name) = split_path(path)?;
        check_namespace_name(name)?;
        validate_name(name)?;
        let parent = self.lookup(parent_path)?;
        let mut parent_inode = self.read_inode(parent)?;
        self.check_directory_mutable(&parent_inode)?;
        match self.find_entry(&parent_inode, name) {
            Ok(_) => return Err(Ext2Error::AlreadyExists),
            Err(Ext2Error::NotFound) => {}
            Err(error) => return Err(error),
        }

        let group = layout::inode_location(&self.superblock, parent)
            .map(|(group, _)| group as usize)
            .unwrap_or(0);
        let child = self.allocate_inode(group, true)?;
        let mut inode = match Inode::empty(child, self.superblock.inode_size() as usize) {
            Ok(inode) => inode,
            Err(error) => {
                let _ = self.free_inode(child, true);
                return Err(error);
            }
        };
        inode.set_mode(S_IFDIR | (mode & 0o7777));
        inode.set_uid(owner.0);
        inode.set_gid(owner.1);
        inode.set_links_count(2);
        let now = self.now();
        inode.set_atime(now);
        inode.set_mtime(now);
        inode.set_ctime(now);
        let block_size = self.superblock.block_size();
        if let Err(error) = inode.set_size(block_size as u64, self.superblock.has_large_file()) {
            let _ = self.free_inode(child, true);
            return Err(error);
        }
        let block = match self.allocate_block(group) {
            Ok(block) => block,
            Err(error) => {
                let _ = self.free_inode(child, true);
                return Err(error);
            }
        };
        let mut data = vec![0u8; block_size];
        init_dot_dotdot_block(&mut data, child, parent, self.has_filetype);
        if let Err(error) = self.write_block(block as u64, &data) {
            let _ = self.free_block(block);
            let _ = self.free_inode(child, true);
            return Err(error);
        }
        inode.set_block(0, block);
        inode.add_sectors(self.sectors_per_block());
        if let Err(error) = self.write_inode(&mut inode) {
            let _ = self.free_block(block);
            let _ = self.free_inode(child, true);
            return Err(error);
        }
        if let Err(error) = self.add_dir_entry(&mut parent_inode, name, child, EXT2_FT_DIR) {
            let _ = self.free_block(block);
            let _ = self.free_inode(child, true);
            return Err(error);
        }
        let links = parent_inode.links_count().saturating_add(1);
        parent_inode.set_links_count(links);
        if let Err(error) = self.write_inode(&mut parent_inode) {
            // Undo the entry and the freshly allocated directory.
            let _ = self.remove_entry(&mut parent_inode, name);
            let _ = self.free_inode_contents(&mut inode);
            let _ = self.free_inode(child, true);
            return Err(error);
        }
        self.device.flush()?;
        Ok(child)
    }

    /// Remove an empty directory, freeing its block and inode.
    pub fn rmdir(&mut self, path: &str) -> Result<(), Ext2Error> {
        self.require_writable()?;
        if path == "/" {
            return Err(Ext2Error::Busy);
        }
        let (parent_path, name) = split_path(path)?;
        check_namespace_name(name)?;
        validate_name(name)?;
        let target = self.lookup(path)?;
        if target == 2 {
            return Err(Ext2Error::Busy);
        }
        let mut inode = self.read_inode(target)?;
        if !inode.is_dir() {
            return Err(Ext2Error::NotDirectory);
        }
        if !self.is_dir_empty(target)? {
            return Err(Ext2Error::NotEmpty);
        }
        let parent = self.lookup(parent_path)?;
        let mut parent_inode = self.read_inode(parent)?;
        self.check_directory_mutable(&parent_inode)?;
        let removed = self.remove_entry(&mut parent_inode, name)?;
        if removed != target {
            return Err(Ext2Error::CorruptDirectory);
        }
        self.free_inode_contents(&mut inode)?;
        inode.set_links_count(0);
        inode.set_dtime(self.now());
        self.write_inode(&mut inode)?;
        self.free_inode(target, true)?;
        let links = parent_inode.links_count().saturating_sub(1);
        parent_inode.set_links_count(links);
        self.write_inode(&mut parent_inode)?;
        self.device.flush()
    }

    /// Remove a non-directory entry. When the last link disappears the inode is
    /// freed immediately unless `still_open` defers it to the final close.
    pub fn unlink(&mut self, path: &str, still_open: bool) -> Result<NodeId, Ext2Error> {
        self.require_writable()?;
        if path == "/" {
            return Err(Ext2Error::NotFile);
        }
        let (parent_path, name) = split_path(path)?;
        check_namespace_name(name)?;
        validate_name(name)?;
        let target = self.lookup(path)?;
        let mut inode = self.read_inode(target)?;
        if inode.is_dir() {
            return Err(Ext2Error::NotFile);
        }
        let parent = self.lookup(parent_path)?;
        let mut parent_inode = self.read_inode(parent)?;
        self.check_directory_mutable(&parent_inode)?;
        let removed = self.remove_entry(&mut parent_inode, name)?;
        if removed != target {
            return Err(Ext2Error::CorruptDirectory);
        }
        let links = inode.links_count().saturating_sub(1);
        inode.set_links_count(links);
        if links == 0 && !still_open {
            self.free_inode_contents(&mut inode)?;
            inode.set_dtime(self.now());
            self.write_inode(&mut inode)?;
            self.free_inode(target, false)?;
        } else {
            // An open descriptor keeps reading the old blocks until the final
            // close calls `release_unlinked_inode`.
            self.write_inode(&mut inode)?;
        }
        self.device.flush()?;
        Ok(target)
    }

    /// Finish the deletion of an inode whose link count reached zero while it
    /// was still open. Linked inodes are left untouched.
    pub fn release_unlinked_inode(&mut self, node: NodeId) -> Result<(), Ext2Error> {
        if self.read_only {
            return Ok(());
        }
        if !self.is_inode_allocated(node)? {
            return Ok(());
        }
        let mut inode = self.read_inode(node)?;
        if inode.links_count() != 0 {
            return Ok(());
        }
        if inode.is_dir() {
            return Err(Ext2Error::NotFile);
        }
        self.free_inode_contents(&mut inode)?;
        inode.set_dtime(self.now());
        self.write_inode(&mut inode)?;
        self.free_inode(node, false)?;
        // The deferred deletion only becomes durable when the last close
        // finishes it.
        self.device.flush()
    }

    /// Move `old_path` to `new_path`, replacing an existing destination when
    /// POSIX allows it. `target_open` mirrors the open-descriptor deferral of
    /// [`Self::unlink`] for a replaced regular file.
    pub fn rename(
        &mut self,
        old_path: &str,
        new_path: &str,
        target_open: bool,
    ) -> Result<(), Ext2Error> {
        self.require_writable()?;
        let (old_parent_path, old_name) = split_path(old_path)?;
        let (new_parent_path, new_name) = split_path(new_path)?;
        check_namespace_name(old_name)?;
        check_namespace_name(new_name)?;
        validate_name(old_name)?;
        validate_name(new_name)?;

        let old_node = self.lookup(old_path)?;
        let new_node = match self.lookup(new_path) {
            Ok(node) => Some(node),
            Err(Ext2Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        if new_node == Some(old_node) {
            // POSIX: renaming a path to itself is a successful no-op.
            return Ok(());
        }

        let mut old_inode = self.read_inode(old_node)?;
        let old_parent = self.lookup(old_parent_path)?;
        let new_parent = self.lookup(new_parent_path)?;
        let mut old_parent_inode = self.read_inode(old_parent)?;
        self.check_directory_mutable(&old_parent_inode)?;
        let mut new_parent_inode = if new_parent == old_parent {
            old_parent_inode.clone()
        } else {
            let inode = self.read_inode(new_parent)?;
            self.check_directory_mutable(&inode)?;
            inode
        };
        if old_inode.is_dir() && self.is_descendant_or_self(new_parent, old_node)? {
            return Err(Ext2Error::InvalidArgument);
        }

        let mut replaced_is_dir = false;
        let mut replaced_file_type = EXT2_FT_REG_FILE;
        if let Some(target) = new_node {
            let target_inode = self.read_inode(target)?;
            if old_inode.is_dir() && !target_inode.is_dir() {
                return Err(Ext2Error::NotDirectory);
            }
            if !old_inode.is_dir() && target_inode.is_dir() {
                return Err(Ext2Error::NotFile);
            }
            if target_inode.is_dir() {
                if !self.is_dir_empty(target)? {
                    return Err(Ext2Error::NotEmpty);
                }
                replaced_is_dir = true;
            }
            replaced_file_type = inode_file_type(&target_inode);
        }

        if old_parent == new_parent {
            if let Some(target) = new_node {
                let removed = self.remove_entry(&mut new_parent_inode, new_name)?;
                if removed != target {
                    return Err(Ext2Error::CorruptDirectory);
                }
            }
            if !self.rename_entry_in_dir(&mut new_parent_inode, old_name, new_name)? {
                let removed = self.remove_entry(&mut new_parent_inode, old_name)?;
                if removed != old_node {
                    return Err(Ext2Error::CorruptDirectory);
                }
                if let Err(error) = self.add_dir_entry(
                    &mut new_parent_inode,
                    new_name,
                    old_node,
                    inode_file_type(&old_inode),
                ) {
                    if let Some(target) = new_node {
                        let _ = self.add_dir_entry(
                            &mut new_parent_inode,
                            new_name,
                            target,
                            replaced_file_type,
                        );
                    }
                    return Err(error);
                }
            }
            if let Some(target) = new_node {
                self.finalize_replaced(
                    target,
                    replaced_is_dir,
                    target_open,
                    &mut new_parent_inode,
                )?;
            }
            self.write_inode(&mut new_parent_inode)?;
            return self.device.flush();
        }

        // Different parents. Remove the destination entry but keep its inode
        // and blocks until the move is committed, so insertion errors can be
        // rolled back by putting the entry back.
        if let Some(target) = new_node {
            let removed = self.remove_entry(&mut new_parent_inode, new_name)?;
            if removed != target {
                return Err(Ext2Error::CorruptDirectory);
            }
        }
        if let Err(error) =
            self.add_dir_entry(&mut new_parent_inode, new_name, old_node, inode_file_type(&old_inode))
        {
            if let Some(target) = new_node {
                let _ = self.add_dir_entry(
                    &mut new_parent_inode,
                    new_name,
                    target,
                    replaced_file_type,
                );
            }
            return Err(error);
        }
        if let Err(error) = self.remove_entry(&mut old_parent_inode, old_name) {
            let _ = self.remove_entry(&mut new_parent_inode, new_name);
            if let Some(target) = new_node {
                let _ = self.add_dir_entry(
                    &mut new_parent_inode,
                    new_name,
                    target,
                    replaced_file_type,
                );
            }
            return Err(error);
        }

        if let Some(target) = new_node {
            self.finalize_replaced(target, replaced_is_dir, target_open, &mut new_parent_inode)?;
        }
        if old_inode.is_dir() {
            let old_links = old_parent_inode.links_count().saturating_sub(1);
            old_parent_inode.set_links_count(old_links);
            self.write_inode(&mut old_parent_inode)?;
            let new_links = new_parent_inode.links_count().saturating_add(1);
            new_parent_inode.set_links_count(new_links);
            self.write_inode(&mut new_parent_inode)?;
            self.update_dotdot(&mut old_inode, new_parent)?;
        } else {
            self.write_inode(&mut old_parent_inode)?;
            self.write_inode(&mut new_parent_inode)?;
        }
        self.device.flush()
    }

    fn is_dir_empty(&mut self, node: NodeId) -> Result<bool, Ext2Error> {
        let mut cursor = DirCursor::new();
        while let Some(entry) = self.read_dir(node, &mut cursor)? {
            if entry.name != "." && entry.name != ".." {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether `node` is `ancestor` itself or one of its descendants.
    fn is_descendant_or_self(
        &mut self,
        node: NodeId,
        ancestor: NodeId,
    ) -> Result<bool, Ext2Error> {
        let mut current = node;
        let limit = self.superblock.inodes_count().max(1);
        for _ in 0..limit {
            if current == ancestor {
                return Ok(true);
            }
            if current == 2 {
                break;
            }
            let inode = self.read_inode(current)?;
            if !inode.is_dir() {
                break;
            }
            current = self.find_entry(&inode, "..")?;
        }
        Ok(false)
    }

    fn find_entry_location(
        &mut self,
        directory: &Inode,
        name: &str,
    ) -> Result<(u64, usize, usize), Ext2Error> {
        if !directory.is_dir() {
            return Err(Ext2Error::NotDirectory);
        }
        let block_size = self.superblock.block_size() as u64;
        let block_count = (directory.size + block_size - 1) / block_size;
        let has_filetype = self.has_filetype;
        for logical in 0..block_count {
            let disk = self.map_block(directory, logical)?;
            if disk == 0 {
                return Err(Ext2Error::CorruptDirectory);
            }
            let data = self.read_block_vec(disk as u64)?;
            let mut offset = 0usize;
            while offset < data.len() {
                let (raw, next) = parse_dir_entry(&data, offset, has_filetype)?;
                if raw.inode != 0 {
                    let candidate = core::str::from_utf8(
                        &data[raw.name_start..raw.name_start + raw.name_len],
                    )
                    .map_err(|_| Ext2Error::CorruptDirectory)?;
                    if candidate == name {
                        return Ok((disk as u64, offset, next - offset));
                    }
                }
                if next >= data.len() {
                    break;
                }
                offset = next;
            }
        }
        Err(Ext2Error::NotFound)
    }

    /// Remove `name` from `directory`, merging the record into its predecessor.
    /// The target inode and its blocks are left untouched for the caller.
    fn remove_entry(&mut self, directory: &mut Inode, name: &str) -> Result<u32, Ext2Error> {
        self.require_writable()?;
        self.check_directory_mutable(directory)?;
        let (disk, offset, _) = self.find_entry_location(directory, name)?;
        let mut data = self.read_block_vec(disk)?;
        let (raw, _) = parse_dir_entry(&data, offset, self.has_filetype)?;
        if raw.inode == 0 {
            return Err(Ext2Error::NotFound);
        }
        remove_dir_entry(&mut data, offset, self.has_filetype)?;
        self.write_block(disk, &data)?;
        self.touch_inode(directory)?;
        Ok(raw.inode)
    }

    fn rename_entry_in_dir(
        &mut self,
        directory: &mut Inode,
        old_name: &str,
        new_name: &str,
    ) -> Result<bool, Ext2Error> {
        let (disk, offset, _) = self.find_entry_location(directory, old_name)?;
        let mut data = self.read_block_vec(disk)?;
        if !rename_dir_entry_in_place(
            &mut data,
            offset,
            new_name.as_bytes(),
            self.has_filetype,
        ) {
            return Ok(false);
        }
        self.write_block(disk, &data)?;
        self.touch_inode(directory)?;
        Ok(true)
    }

    fn update_dotdot(&mut self, directory: &mut Inode, parent: NodeId) -> Result<(), Ext2Error> {
        let (disk, offset, _) = self.find_entry_location(directory, "..")?;
        let mut data = self.read_block_vec(disk)?;
        dir::set_entry_inode(&mut data, offset, parent)?;
        self.write_block(disk, &data)?;
        self.touch_inode(directory)
    }

    fn free_inode_contents(&mut self, inode: &mut Inode) -> Result<(), Ext2Error> {
        if inode.kind() == FileType::Symlink {
            use structs::u32_at;
            if u32_at(inode.raw(), 28) == 0 {
                for i in 0..15 {
                    inode.set_block(i, 0);
                }
                return inode.set_size(0, self.superblock.has_large_file());
            }
        }
        self.free_blocks_from(inode, 0)?;
        inode.set_size(0, self.superblock.has_large_file())
    }

    fn finalize_replaced(
        &mut self,
        target: NodeId,
        is_dir: bool,
        still_open: bool,
        parent: &mut Inode,
    ) -> Result<(), Ext2Error> {
        let mut inode = self.read_inode(target)?;
        if is_dir {
            self.free_inode_contents(&mut inode)?;
            inode.set_links_count(0);
            inode.set_dtime(self.now());
            self.write_inode(&mut inode)?;
            self.free_inode(target, true)?;
            let links = parent.links_count().saturating_sub(1);
            parent.set_links_count(links);
            self.touch_inode(parent)
        } else {
            let links = inode.links_count().saturating_sub(1);
            inode.set_links_count(links);
            if links == 0 && !still_open {
                self.free_inode_contents(&mut inode)?;
                inode.set_dtime(self.now());
                self.write_inode(&mut inode)?;
                self.free_inode(target, false)
            } else {
                self.write_inode(&mut inode)
            }
        }
    }

    pub fn read_file(
        &mut self,
        node: NodeId,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, Ext2Error> {
        let inode = self.read_inode(node)?;
        if inode.kind() != FileType::Regular {
            return Err(Ext2Error::NotFile);
        }
        if offset >= inode.size || buffer.is_empty() {
            return Ok(0);
        }
        let block_size = self.superblock.block_size();
        let mut done = 0;
        while done < buffer.len() && offset + (done as u64) < inode.size {
            let current = offset + done as u64;
            let logical = current / block_size as u64;
            let within = (current % block_size as u64) as usize;
            let remaining_file = (inode.size - current) as usize;
            let available = (block_size - within)
                .min(buffer.len() - done)
                .min(remaining_file);
            let disk_block = self.map_block(&inode, logical)?;
            if disk_block == 0 {
                buffer[done..done + available].fill(0);
            } else {
                let data = self.block(disk_block as u64)?;
                buffer[done..done + available].copy_from_slice(&data[within..within + available]);
            }
            done += available;
        }
        Ok(done)
    }

    /// Write `buffer` at `offset`, allocating blocks as needed.
    ///
    /// A partial write commits the bytes already written when the allocator
    /// runs out of space, which matches the usual short-write semantics.
    pub fn write_file(
        &mut self,
        node: NodeId,
        offset: u64,
        buffer: &[u8],
    ) -> Result<usize, Ext2Error> {
        self.require_writable()?;
        let mut inode = self.read_inode(node)?;
        if inode.kind() != FileType::Regular {
            return Err(Ext2Error::NotFile);
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        let block_size = self.superblock.block_size();
        let old_size = inode.size;
        let large_file = self.superblock.has_large_file();
        let end = offset
            .checked_add(buffer.len() as u64)
            .ok_or(Ext2Error::FileTooLarge)?;
        if end > self.max_file_size(&inode) {
            return Err(Ext2Error::FileTooLarge);
        }
        // A write past the old end leaves a hole. Zero the stale tail of the
        // old last block so the gap reads back as zeros.
        if offset > old_size {
            let old_last = old_size / block_size as u64;
            let old_within = (old_size % block_size as u64) as usize;
            if old_within != 0 {
                let disk = self.map_block(&inode, old_last)?;
                if disk != 0 {
                    let mut data = self.read_block_vec(disk as u64)?;
                    data[old_within..].fill(0);
                    self.write_block(disk as u64, &data)?;
                }
            }
        }
        let mut done = 0usize;
        let mut failure: Option<Ext2Error> = None;
        while done < buffer.len() {
            let current = offset + done as u64;
            let logical = current / block_size as u64;
            let within = (current % block_size as u64) as usize;
            let chunk = (block_size - within).min(buffer.len() - done);
            let disk = match self.ensure_block(&mut inode, logical) {
                Ok(block) => block,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            };
            let extending = current + chunk as u64 > old_size;
            if within == 0 && chunk == block_size {
                self.write_block(disk as u64, &buffer[done..done + chunk])?;
            } else {
                let mut data = self.read_block_vec(disk as u64)?;
                if current > old_size {
                    let hole_start = if old_size / block_size as u64 == logical {
                        (old_size % block_size as u64) as usize
                    } else {
                        0
                    };
                    if hole_start < within {
                        data[hole_start..within].fill(0);
                    }
                }
                data[within..within + chunk].copy_from_slice(&buffer[done..done + chunk]);
                // Extending the file leaves a zero-filled tail in its last
                // partial block, so later reads never expose stale bytes.
                if done + chunk == buffer.len() && extending && within + chunk < block_size {
                    data[within + chunk..].fill(0);
                }
                self.write_block(disk as u64, &data)?;
            }
            done += chunk;
        }
        let new_size = (offset + done as u64).max(old_size);
        if done > 0 || new_size != old_size {
            inode.set_size(new_size, large_file)?;
            let now = self.now();
            inode.set_mtime(now);
            inode.set_ctime(now);
            self.write_inode(&mut inode)?;
        }
        let written = match failure {
            Some(error) if done == 0 => Err(error),
            Some(_) => Ok(done),
            None => Ok(done),
        };
        // A partial write still commits its prefix, so flush either way but
        // never mask the error that stopped the transfer.
        match written {
            Ok(count) => {
                self.device.flush()?;
                Ok(count)
            }
            Err(error) => Err(error),
        }
    }

    /// Change a regular file's size, zeroing the new tail when shrinking and
    /// leaving sparse holes when growing.
    pub fn truncate_inode(&mut self, node: NodeId, new_size: u64) -> Result<(), Ext2Error> {
        self.require_writable()?;
        let mut inode = self.read_inode(node)?;
        if inode.kind() != FileType::Regular {
            return Err(Ext2Error::NotFile);
        }
        let block_size = self.superblock.block_size();
        let large_file = self.superblock.has_large_file();
        if new_size > self.max_file_size(&inode) {
            return Err(Ext2Error::FileTooLarge);
        }
        let old_size = inode.size;
        if new_size > old_size {
            let old_last = old_size / block_size as u64;
            let old_within = (old_size % block_size as u64) as usize;
            if old_within != 0 {
                let disk = self.map_block(&inode, old_last)?;
                if disk != 0 {
                    let mut data = self.read_block_vec(disk as u64)?;
                    let end = if new_size / block_size as u64 == old_last {
                        (new_size % block_size as u64) as usize
                    } else {
                        block_size
                    };
                    data[old_within..end].fill(0);
                    self.write_block(disk as u64, &data)?;
                }
            }
        } else if new_size < old_size {
            let new_last = new_size / block_size as u64;
            let within = (new_size % block_size as u64) as usize;
            if within != 0 {
                let disk = self.map_block(&inode, new_last)?;
                if disk != 0 {
                    let mut data = self.read_block_vec(disk as u64)?;
                    data[within..].fill(0);
                    self.write_block(disk as u64, &data)?;
                }
            }
            let start_logical = (new_size + block_size as u64 - 1) / block_size as u64;
            self.free_blocks_from(&mut inode, start_logical)?;
        }
        inode.set_size(new_size, large_file)?;
        let now = self.now();
        inode.set_mtime(now);
        inode.set_ctime(now);
        self.write_inode(&mut inode)?;
        self.device.flush()
    }

    /// Free every data and indirect block at or after `start_logical`.
    fn free_blocks_from(
        &mut self,
        inode: &mut Inode,
        start_logical: u64,
    ) -> Result<(), Ext2Error> {
        self.require_writable()?;
        let block_size = self.superblock.block_size();
        let pointers = (block_size / 4) as u64;
        let sectors = self.sectors_per_block();
        let mut freed = 0u64;
        if start_logical < 12 {
            for index in start_logical as usize..12 {
                let block = inode.block(index);
                if block != 0 {
                    self.free_block(block)?;
                    inode.set_block(index, 0);
                    freed += 1;
                }
            }
        }
        let singly_start = 12u64;
        let singly_end = singly_start + pointers;
        let doubly_end = singly_end + pointers * pointers;
        let triply_end = doubly_end + pointers * pointers * pointers;
        if start_logical < singly_end {
            let block = inode.block(12);
            if block != 0 {
                let count = if start_logical <= singly_start {
                    self.free_indirect_tree(block, 1)?
                } else {
                    self.free_indirect_range(block, 1, start_logical - singly_start)?
                };
                if start_logical <= singly_start {
                    inode.set_block(12, 0);
                }
                freed += count;
            }
        }
        if start_logical < doubly_end {
            let block = inode.block(13);
            if block != 0 {
                let count = if start_logical <= singly_end {
                    self.free_indirect_tree(block, 2)?
                } else {
                    self.free_indirect_range(block, 2, start_logical - singly_end)?
                };
                if start_logical <= singly_end {
                    inode.set_block(13, 0);
                }
                freed += count;
            }
        }
        if start_logical < triply_end {
            let block = inode.block(14);
            if block != 0 {
                let count = if start_logical <= doubly_end {
                    self.free_indirect_tree(block, 3)?
                } else {
                    self.free_indirect_range(block, 3, start_logical - doubly_end)?
                };
                if start_logical <= doubly_end {
                    inode.set_block(14, 0);
                }
                freed += count;
            }
        }
        if freed != 0 {
            let sectors_freed = freed
                .saturating_mul(sectors as u64)
                .min(u32::MAX as u64) as u32;
            inode.sub_sectors(sectors_freed);
        }
        Ok(())
    }

    fn max_file_size(&self, inode: &Inode) -> u64 {
        let block_size = self.superblock.block_size() as u64;
        let pointers = (self.superblock.block_size() / 4) as u64;
        let total = 12u64
            .saturating_add(pointers)
            .saturating_add(pointers.saturating_mul(pointers))
            .saturating_add(
                pointers
                    .saturating_mul(pointers)
                    .saturating_mul(pointers),
            );
        let max = total.saturating_mul(block_size);
        if inode.kind() == FileType::Regular && self.superblock.has_large_file() {
            max
        } else {
            max.min(u32::MAX as u64)
        }
    }

    fn sectors_per_block(&self) -> u32 {
        (self.superblock.block_size() / 512) as u32
    }

    /// Return the disk block for `logical`, allocating it (and any missing
    /// indirect blocks) when necessary.
    fn ensure_block(&mut self, inode: &mut Inode, logical: u64) -> Result<u32, Ext2Error> {
        self.require_writable()?;
        let block_size = self.superblock.block_size();
        let pointers = (block_size / 4) as u64;
        let path = block_path(logical, pointers);
        if path == BlockPath::OutOfRange {
            return Err(Ext2Error::FileTooLarge);
        }
        if !self.superblock.has_large_file()
            && logical
                .saturating_add(1)
                .saturating_mul(block_size as u64)
                > u32::MAX as u64
        {
            return Err(Ext2Error::FileTooLarge);
        }
        let group = layout::inode_location(&self.superblock, inode.number)
            .map(|(group, _)| group as usize)
            .unwrap_or(0);
        let sectors = self.sectors_per_block();
        let mut allocations: Vec<Allocation> = Vec::new();
        let result = match path {
            BlockPath::Direct(index) => {
                let existing = inode.block(index);
                if existing != 0 {
                    Ok(existing)
                } else {
                    let block = self.allocate_block(group)?;
                    allocations.push(Allocation::Inode(index, block));
                    self.zero_block(block)?;
                    inode.set_block(index, block);
                    Ok(block)
                }
            }
            BlockPath::Singly(index) => {
                self.ensure_indirect(inode, 12, &[index], group, &mut allocations)
            }
            BlockPath::Doubly(first, second) => {
                self.ensure_indirect(inode, 13, &[first, second], group, &mut allocations)
            }
            BlockPath::Triply(first, second, third) => {
                self.ensure_indirect(inode, 14, &[first, second, third], group, &mut allocations)
            }
            BlockPath::OutOfRange => Err(Ext2Error::FileTooLarge),
        };
        match result {
            Ok(block) => {
                if !allocations.is_empty() {
                    inode.add_sectors(sectors.saturating_mul(allocations.len() as u32));
                }
                Ok(block)
            }
            Err(error) => {
                self.rollback_allocations(inode, &allocations);
                Err(error)
            }
        }
    }

    fn ensure_indirect(
        &mut self,
        inode: &mut Inode,
        root_index: usize,
        indices: &[u64],
        group: usize,
        allocations: &mut Vec<Allocation>,
    ) -> Result<u32, Ext2Error> {
        if inode.block(root_index) == 0 {
            let block = self.allocate_block(group)?;
            allocations.push(Allocation::Inode(root_index, block));
            self.zero_block(block)?;
            inode.set_block(root_index, block);
        }
        let mut current = inode.block(root_index);
        for (depth, &index) in indices.iter().enumerate() {
            let last = depth + 1 == indices.len();
            let mut data = self.read_block_vec(current as u64)?;
            let child = read_pointer(&data, index as usize);
            if last {
                if child != 0 {
                    return Ok(child);
                }
                let block = self.allocate_block(group)?;
                allocations.push(Allocation::Parent(current, index as usize, block));
                self.zero_block(block)?;
                write_pointer(&mut data, index as usize, block);
                self.write_block(current as u64, &data)?;
                return Ok(block);
            }
            if child == 0 {
                let block = self.allocate_block(group)?;
                allocations.push(Allocation::Parent(current, index as usize, block));
                self.zero_block(block)?;
                write_pointer(&mut data, index as usize, block);
                self.write_block(current as u64, &data)?;
                current = block;
            } else {
                current = child;
            }
        }
        Err(Ext2Error::InvalidBlock)
    }

    fn rollback_allocations(&mut self, inode: &mut Inode, allocations: &[Allocation]) {
        for allocation in allocations.iter().rev() {
            match *allocation {
                Allocation::Inode(index, block) => {
                    inode.set_block(index, 0);
                    let _ = self.free_block(block);
                }
                Allocation::Parent(parent, index, block) => {
                    if let Ok(mut data) = self.read_block_vec(parent as u64) {
                        write_pointer(&mut data, index, 0);
                        let _ = self.write_block(parent as u64, &data);
                    }
                    let _ = self.free_block(block);
                }
            }
        }
    }

    fn zero_block(&mut self, block: u32) -> Result<(), Ext2Error> {
        let zeros = vec![0u8; self.superblock.block_size()];
        self.write_block(block as u64, &zeros)
    }

    fn free_indirect_tree(&mut self, block: u32, level: u8) -> Result<u64, Ext2Error> {
        if block == 0 {
            return Ok(0);
        }
        let pointers = (self.superblock.block_size() / 4) as usize;
        let data = self.read_block_vec(block as u64)?;
        let mut freed = 0u64;
        for index in 0..pointers {
            let child = read_pointer(&data, index);
            if child == 0 {
                continue;
            }
            if level == 1 {
                self.free_block(child)?;
                freed += 1;
            } else {
                freed += self.free_indirect_tree(child, level - 1)?;
            }
        }
        self.free_block(block)?;
        Ok(freed + 1)
    }

    /// Free entries at or after `start` inside an indirect subtree. The
    /// subtree root is kept unless `start` is zero.
    fn free_indirect_range(
        &mut self,
        block: u32,
        level: u8,
        start: u64,
    ) -> Result<u64, Ext2Error> {
        if block == 0 {
            return Ok(0);
        }
        if start == 0 {
            return self.free_indirect_tree(block, level);
        }
        let pointers = (self.superblock.block_size() / 4) as u64;
        let mut data = self.read_block_vec(block as u64)?;
        let mut freed = 0u64;
        if level == 1 {
            for index in start..pointers {
                let child = read_pointer(&data, index as usize);
                if child != 0 {
                    self.free_block(child)?;
                    freed += 1;
                    write_pointer(&mut data, index as usize, 0);
                }
            }
        } else {
            let span = pointers.pow((level - 1) as u32);
            let first = start / span;
            let offset = start % span;
            for index in first..pointers {
                let child = read_pointer(&data, index as usize);
                if child == 0 {
                    continue;
                }
                if index == first && offset != 0 {
                    freed += self.free_indirect_range(child, level - 1, offset)?;
                } else {
                    freed += self.free_indirect_tree(child, level - 1)?;
                }
                write_pointer(&mut data, index as usize, 0);
            }
        }
        self.write_block(block as u64, &data)?;
        Ok(freed)
    }

    pub fn read_dir(
        &mut self,
        node: NodeId,
        cursor: &mut DirCursor,
    ) -> Result<Option<DirEntry>, Ext2Error> {
        let inode = self.read_inode(node)?;
        if !inode.is_dir() {
            return Err(Ext2Error::NotDirectory);
        }
        let block_size = self.superblock.block_size() as u64;
        let has_filetype = self.has_filetype;
        let inodes_count = self.superblock.inodes_count();
        loop {
            if cursor.block * block_size >= inode.size {
                return Ok(None);
            }
            let disk_block = self.map_block(&inode, cursor.block)?;
            if disk_block == 0 {
                return Err(Ext2Error::CorruptDirectory);
            }
            let data = self.block(disk_block as u64)?;
            let offset = cursor.offset as usize;
            if offset >= data.len() {
                cursor.block += 1;
                cursor.offset = 0;
                continue;
            }
            let (raw, next) = parse_dir_entry(data, offset, has_filetype)?;
            if next >= data.len() {
                cursor.block += 1;
                cursor.offset = 0;
            } else {
                cursor.offset = next as u16;
            }
            if raw.inode == 0 {
                continue;
            }
            if raw.inode > inodes_count {
                return Err(Ext2Error::CorruptDirectory);
            }
            let name = core::str::from_utf8(&data[raw.name_start..raw.name_start + raw.name_len])
                .map_err(|_| Ext2Error::CorruptDirectory)?;
            let kind = match raw.file_type {
                1 => FileType::Regular,
                2 => FileType::Directory,
                6 => FileType::Socket,
                7 => FileType::Symlink,
                _ => FileType::Other,
            };
            return Ok(Some(DirEntry {
                node: raw.inode,
                name: String::from(name),
                kind,
            }));
        }
    }

    fn find_entry(&mut self, directory: &Inode, name: &str) -> Result<u32, Ext2Error> {
        if !directory.is_dir() {
            return Err(Ext2Error::NotDirectory);
        }
        let mut cursor = DirCursor::new();
        while let Some(entry) = self.read_dir(directory.number, &mut cursor)? {
            if entry.name == name {
                return Ok(entry.node);
            }
        }
        Err(Ext2Error::NotFound)
    }

    fn read_inode(&mut self, number: u32) -> Result<Inode, Ext2Error> {
        if number == 0 || number > self.superblock.inodes_count() {
            return Err(Ext2Error::InodeOutOfRange(number));
        }
        let index = (number - 1) as u64;
        let group = (index / self.superblock.inodes_per_group() as u64) as usize;
        let within_group = index % self.superblock.inodes_per_group() as u64;
        let descriptor = self
            .groups
            .get(group)
            .ok_or(Ext2Error::InodeOutOfRange(number))?;
        let inode_size = self.superblock.inode_size() as u64;
        let table_offset = descriptor.inode_table as u64 * self.superblock.block_size() as u64;
        let offset = table_offset + within_group * inode_size;
        let block_index = offset / self.superblock.block_size() as u64;
        let within_block = (offset % self.superblock.block_size() as u64) as usize;
        let size = self.superblock.inode_size() as usize;
        if within_block + size > self.superblock.block_size() {
            return Err(Ext2Error::CorruptInode);
        }
        let large_file = self.superblock.has_large_file();
        let data = self.block(block_index)?;
        parse_inode(number, &data[within_block..within_block + size], large_file)
    }

    /// Read-modify-write the inode-table block, preserving fields that this
    /// kernel never interpreted.
    fn write_inode(&mut self, inode: &mut Inode) -> Result<(), Ext2Error> {
        self.require_writable()?;
        if inode.number == 0 || inode.number > self.superblock.inodes_count() {
            return Err(Ext2Error::InodeOutOfRange(inode.number));
        }
        inode.sync_raw(self.superblock.has_large_file())?;
        let inode_size = self.superblock.inode_size() as usize;
        if inode.raw().len() != inode_size {
            return Err(Ext2Error::CorruptInode);
        }
        let index = (inode.number - 1) as u64;
        let group = (index / self.superblock.inodes_per_group() as u64) as usize;
        let within_group = index % self.superblock.inodes_per_group() as u64;
        let descriptor = *self
            .groups
            .get(group)
            .ok_or(Ext2Error::InodeOutOfRange(inode.number))?;
        let block_size = self.superblock.block_size();
        let table_offset = descriptor.inode_table as u64 * block_size as u64;
        let offset = table_offset + within_group * inode_size as u64;
        let block_index = offset / block_size as u64;
        let within_block = (offset % block_size as u64) as usize;
        if within_block + inode_size > block_size {
            return Err(Ext2Error::CorruptInode);
        }
        let mut data = self.read_block_vec(block_index)?;
        data[within_block..within_block + inode_size].copy_from_slice(inode.raw());
        self.write_block(block_index, &data)
    }

    fn block(&mut self, block: u64) -> Result<&[u8], Ext2Error> {
        if block >= self.superblock.blocks_count() as u64 {
            return Err(Ext2Error::OutOfBounds);
        }
        let block_size = self.superblock.block_size();
        self.cache.get(&mut self.device, block, block_size)
    }

    fn read_block_vec(&mut self, block: u64) -> Result<Vec<u8>, Ext2Error> {
        if block >= self.superblock.blocks_count() as u64 {
            return Err(Ext2Error::OutOfBounds);
        }
        let block_size = self.superblock.block_size();
        self.cache.read_vec(&mut self.device, block, block_size)
    }

    fn write_block(&mut self, block: u64, data: &[u8]) -> Result<(), Ext2Error> {
        self.require_writable()?;
        if block >= self.superblock.blocks_count() as u64 {
            return Err(Ext2Error::OutOfBounds);
        }
        let block_size = self.superblock.block_size();
        self.cache.write(&mut self.device, block, block_size, data)
    }

    fn map_block(&mut self, inode: &Inode, logical: u64) -> Result<u32, Ext2Error> {
        let pointers = (self.superblock.block_size() / 4) as u64;
        match block_path(logical, pointers) {
            BlockPath::Direct(index) => Ok(inode.blocks[index]),
            BlockPath::Singly(index) => {
                let indirect = inode.blocks[12];
                if indirect == 0 {
                    return Ok(0);
                }
                let data = self.block(indirect as u64)?;
                Ok(read_pointer(data, index as usize))
            }
            BlockPath::Doubly(first, second) => {
                let indirect = inode.blocks[13];
                if indirect == 0 {
                    return Ok(0);
                }
                let data = self.block(indirect as u64)?;
                let next = read_pointer(data, first as usize);
                if next == 0 {
                    return Ok(0);
                }
                let data = self.block(next as u64)?;
                Ok(read_pointer(data, second as usize))
            }
            BlockPath::Triply(first, second, third) => {
                let indirect = inode.blocks[14];
                if indirect == 0 {
                    return Ok(0);
                }
                let data = self.block(indirect as u64)?;
                let next = read_pointer(data, first as usize);
                if next == 0 {
                    return Ok(0);
                }
                let data = self.block(next as u64)?;
                let next = read_pointer(data, second as usize);
                if next == 0 {
                    return Ok(0);
                }
                let data = self.block(next as u64)?;
                Ok(read_pointer(data, third as usize))
            }
            BlockPath::OutOfRange => Err(Ext2Error::InvalidBlock),
        }
    }
}

/// Split a path into its parent and final component, without applying the
/// dot-entry rules that namespace mutators need to distinguish.
fn split_path(path: &str) -> Result<(&str, &str), Ext2Error> {
    if path.is_empty() || path.ends_with('/') {
        return Err(Ext2Error::InvalidPath);
    }
    let (parent, name) = match path.rfind('/') {
        Some(index) => {
            let parent = if index == 0 { "/" } else { &path[..index] };
            (parent, &path[index + 1..])
        }
        None => ("/", path),
    };
    if name.is_empty() {
        return Err(Ext2Error::InvalidPath);
    }
    Ok((parent, name))
}

fn split_parent(path: &str) -> Result<(&str, &str), Ext2Error> {
    let (parent, name) = split_path(path)?;
    check_namespace_name(name)?;
    Ok((parent, name))
}

/// `.` and `..` are never valid final components for a namespace mutation.
fn check_namespace_name(name: &str) -> Result<(), Ext2Error> {
    match name {
        "." => Err(Ext2Error::InvalidArgument),
        ".." => Err(Ext2Error::Busy),
        _ => Ok(()),
    }
}

fn inode_file_type(inode: &Inode) -> u8 {
    use super::vfs::FileType;
    match inode.kind() {
        FileType::Directory => EXT2_FT_DIR,
        FileType::Symlink => EXT2_FT_SYMLINK,
        FileType::Socket => EXT2_FT_SOCK,
        _ => EXT2_FT_REG_FILE,
    }
}

fn validate_name(name: &str) -> Result<(), Ext2Error> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 255 {
        return Err(Ext2Error::InvalidPath);
    }
    if bytes.iter().any(|byte| *byte == b'/' || *byte == 0) {
        return Err(Ext2Error::InvalidPath);
    }
    Ok(())
}

fn read_groups<D: BlockDevice>(
    device: &mut D,
    cache: &mut BlockCache,
    superblock: &Superblock,
) -> Result<Vec<GroupDescriptor>, Ext2Error> {
    let groups = superblock.groups();
    let total = groups as usize * GROUP_DESCRIPTOR_SIZE;
    let table_block = (superblock.first_data_block() + 1) as u64;
    let table_blocks = (total + superblock.block_size() - 1) / superblock.block_size();
    let mut raw = Vec::with_capacity(total);
    for index in 0..table_blocks {
        let block = table_block + index as u64;
        if block >= superblock.blocks_count() as u64 {
            return Err(Ext2Error::OutOfBounds);
        }
        let data = cache.get(device, block, superblock.block_size())?;
        let remaining = total - raw.len();
        let take = remaining.min(superblock.block_size());
        raw.extend_from_slice(&data[..take]);
    }
    let mut descriptors = Vec::with_capacity(groups as usize);
    for index in 0..groups as usize {
        let descriptor = GroupDescriptor::parse(&raw[index * GROUP_DESCRIPTOR_SIZE..])?;
        if descriptor.block_bitmap == 0
            || descriptor.block_bitmap >= superblock.blocks_count()
            || descriptor.inode_bitmap == 0
            || descriptor.inode_bitmap >= superblock.blocks_count()
            || descriptor.inode_table == 0
            || descriptor.inode_table >= superblock.blocks_count()
        {
            return Err(Ext2Error::CorruptInode);
        }
        descriptors.push(descriptor);
    }
    Ok(descriptors)
}

impl<D: BlockDevice + Send> FileSystem for Ext2<D> {
    fn open(&mut self, path: &str) -> Result<NodeId, VfsError> {
        self.lookup(path).map_err(VfsError::from)
    }

    fn open_with_flags(
        &mut self,
        path: &str,
        flags: u32,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, VfsError> {
        self.open_flags(path, flags, mode, owner).map_err(VfsError::from)
    }

    fn mkdir(&mut self, path: &str, mode: u16, owner: (u32, u32)) -> Result<NodeId, VfsError> {
        Ext2::mkdir(self, path, mode, owner).map_err(VfsError::from)
    }

    fn create_socket(
        &mut self,
        path: &str,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, VfsError> {
        Ext2::create_socket(self, path, mode, owner).map_err(VfsError::from)
    }

    fn rmdir(&mut self, path: &str) -> Result<(), VfsError> {
        Ext2::rmdir(self, path).map_err(VfsError::from)
    }

    fn unlink(&mut self, path: &str, still_open: bool) -> Result<NodeId, VfsError> {
        Ext2::unlink(self, path, still_open).map_err(VfsError::from)
    }

    fn rename(
        &mut self,
        old_path: &str,
        new_path: &str,
        target_open: bool,
    ) -> Result<(), VfsError> {
        Ext2::rename(self, old_path, new_path, target_open).map_err(VfsError::from)
    }

    fn release_unlinked(&mut self, node: NodeId) -> Result<(), VfsError> {
        Ext2::release_unlinked_inode(self, node).map_err(VfsError::from)
    }

    fn stat(&mut self, node: NodeId) -> Result<Stat, VfsError> {
        self.stat_inode(node).map_err(VfsError::from)
    }

    fn read(&mut self, node: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
        self.read_file(node, offset, buffer).map_err(VfsError::from)
    }

    fn write(&mut self, node: NodeId, offset: u64, buffer: &[u8]) -> Result<usize, VfsError> {
        self.write_file(node, offset, buffer).map_err(VfsError::from)
    }

    fn truncate(&mut self, node: NodeId, size: u64) -> Result<(), VfsError> {
        self.truncate_inode(node, size).map_err(VfsError::from)
    }

    fn sync(&mut self) -> Result<(), VfsError> {
        Ext2::sync(self).map_err(VfsError::from)
    }

    fn symlink(&mut self, path: &str, target: &str, owner: (u32, u32)) -> Result<NodeId, VfsError> {
        Ext2::create_symlink(self, path, target, owner).map_err(VfsError::from)
    }

    fn link(&mut self, oldpath: &str, newpath: &str) -> Result<(), VfsError> {
        Ext2::create_link(self, oldpath, newpath).map_err(VfsError::from)
    }

    fn readlink(&mut self, node: NodeId, buf: &mut [u8]) -> Result<usize, VfsError> {
        Ext2::read_symlink(self, node, buf).map_err(VfsError::from)
    }

    fn chmod(&mut self, node: NodeId, mode: u16) -> Result<(), VfsError> {
        Ext2::chmod_inode(self, node, mode).map_err(VfsError::from)
    }

    fn chown(&mut self, node: NodeId, uid: Option<u32>, gid: Option<u32>) -> Result<(), VfsError> {
        Ext2::chown_inode(self, node, uid, gid).map_err(VfsError::from)
    }

    fn utimens(
        &mut self,
        node: NodeId,
        atime: Option<u32>,
        mtime: Option<u32>,
    ) -> Result<(), VfsError> {
        Ext2::utimens_inode(self, node, atime, mtime).map_err(VfsError::from)
    }

    fn readdir(
        &mut self,
        node: NodeId,
        cursor: &mut DirCursor,
    ) -> Result<Option<DirEntry>, VfsError> {
        self.read_dir(node, cursor).map_err(VfsError::from)
    }
}
