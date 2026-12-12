use super::vfs::{DirCursor, DirEntry, FileSystem, FileType, NodeId, Stat, VfsError};
use alloc::string::String;

pub const INODE_ROOT: NodeId = 1;
pub const INODE_NULL: NodeId = 2;
pub const INODE_ZERO: NodeId = 3;
pub const INODE_FULL: NodeId = 4;
pub const INODE_URANDOM: NodeId = 5;
pub const INODE_RANDOM: NodeId = 6;
pub const INODE_TTY: NodeId = 7;
pub const INODE_CONSOLE: NodeId = 8;

static ENTRIES: &[(&str, NodeId)] = &[
    ("null", INODE_NULL),
    ("zero", INODE_ZERO),
    ("full", INODE_FULL),
    ("urandom", INODE_URANDOM),
    ("random", INODE_RANDOM),
    ("tty", INODE_TTY),
    ("console", INODE_CONSOLE),
];

pub struct DevFs {
    rng: u64,
}

impl DevFs {
    pub fn new(seed: u64) -> Self {
        Self { rng: if seed == 0 { 1 } else { seed } }
    }

    fn xorshift(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
}

impl FileSystem for DevFs {
    fn open(&mut self, path: &str) -> Result<NodeId, VfsError> {
        match path {
            "/" => Ok(INODE_ROOT),
            "/null" => Ok(INODE_NULL),
            "/zero" => Ok(INODE_ZERO),
            "/full" => Ok(INODE_FULL),
            "/urandom" => Ok(INODE_URANDOM),
            "/random" => Ok(INODE_RANDOM),
            "/tty" => Ok(INODE_TTY),
            "/console" => Ok(INODE_CONSOLE),
            _ => Err(VfsError::NotFound),
        }
    }

    fn stat(&mut self, node: NodeId) -> Result<Stat, VfsError> {
        match node {
            INODE_ROOT => Ok(Stat { node, size: 0, mode: 0o755, kind: FileType::Directory, uid: 0, gid: 0 }),
            INODE_NULL => Ok(Stat { node, size: 0, mode: 0o666, kind: FileType::CharDevice, uid: 0, gid: 0 }),
            INODE_ZERO => Ok(Stat { node, size: 0, mode: 0o666, kind: FileType::CharDevice, uid: 0, gid: 0 }),
            INODE_FULL => Ok(Stat { node, size: 0, mode: 0o666, kind: FileType::CharDevice, uid: 0, gid: 0 }),
            INODE_URANDOM => Ok(Stat { node, size: 0, mode: 0o666, kind: FileType::CharDevice, uid: 0, gid: 0 }),
            INODE_RANDOM => Ok(Stat { node, size: 0, mode: 0o666, kind: FileType::CharDevice, uid: 0, gid: 0 }),
            INODE_TTY => Ok(Stat { node, size: 0, mode: 0o666, kind: FileType::CharDevice, uid: 0, gid: 0 }),
            INODE_CONSOLE => Ok(Stat { node, size: 0, mode: 0o600, kind: FileType::CharDevice, uid: 0, gid: 0 }),
            _ => Err(VfsError::NotFound),
        }
    }

    fn read(&mut self, node: NodeId, _offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
        match node {
            INODE_NULL => Ok(0),
            INODE_ZERO | INODE_FULL => {
                for b in buffer.iter_mut() { *b = 0; }
                Ok(buffer.len())
            }
            INODE_URANDOM | INODE_RANDOM => {
                let mut i = 0;
                while i + 8 <= buffer.len() {
                    let r = self.xorshift();
                    buffer[i..i+8].copy_from_slice(&r.to_le_bytes());
                    i += 8;
                }
                if i < buffer.len() {
                    let r = self.xorshift();
                    let bytes = r.to_le_bytes();
                    for (dst, src) in buffer[i..].iter_mut().zip(bytes.iter()) {
                        *dst = *src;
                    }
                }
                Ok(buffer.len())
            }
            INODE_TTY | INODE_CONSOLE => Err(VfsError::Unsupported),
            _ => Err(VfsError::NotFound),
        }
    }

    fn write(&mut self, node: NodeId, _offset: u64, buffer: &[u8]) -> Result<usize, VfsError> {
        match node {
            INODE_NULL | INODE_ZERO | INODE_URANDOM | INODE_RANDOM => Ok(buffer.len()),
            INODE_FULL => Err(VfsError::NoSpace),
            INODE_TTY | INODE_CONSOLE => Err(VfsError::Unsupported),
            _ => Err(VfsError::NotFound),
        }
    }

    fn truncate(&mut self, node: NodeId, _size: u64) -> Result<(), VfsError> {
        match node {
            INODE_NULL => Ok(()),
            INODE_ROOT => Err(VfsError::NotFile),
            _ => Err(VfsError::ReadOnly),
        }
    }

    fn readdir(&mut self, node: NodeId, cursor: &mut DirCursor) -> Result<Option<DirEntry>, VfsError> {
        if node != INODE_ROOT { return Err(VfsError::NotDirectory); }
        match cursor.offset as usize {
            0 => {
                cursor.offset = 1;
                Ok(Some(DirEntry { node: INODE_ROOT, name: String::from("."), kind: FileType::Directory }))
            }
            1 => {
                cursor.offset = 2;
                Ok(Some(DirEntry { node: INODE_ROOT, name: String::from(".."), kind: FileType::Directory }))
            }
            n => {
                let idx = n - 2;
                if idx >= ENTRIES.len() { return Ok(None); }
                let (name, inode) = ENTRIES[idx];
                cursor.offset += 1;
                Ok(Some(DirEntry { node: inode, name: String::from(name), kind: FileType::CharDevice }))
            }
        }
    }

    fn chmod(&mut self, _node: NodeId, _mode: u16) -> Result<(), VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn chown(&mut self, _node: NodeId, _uid: Option<u32>, _gid: Option<u32>) -> Result<(), VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn utimens(
        &mut self,
        _node: NodeId,
        _atime: Option<u32>,
        _mtime: Option<u32>,
    ) -> Result<(), VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn mkdir(&mut self, _path: &str, _mode: u16, _owner: (u32, u32)) -> Result<NodeId, VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn create_socket(
        &mut self,
        _path: &str,
        _mode: u16,
        _owner: (u32, u32),
    ) -> Result<NodeId, VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn rmdir(&mut self, _path: &str) -> Result<(), VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn unlink(&mut self, _path: &str, _still_open: bool) -> Result<NodeId, VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn rename(&mut self, _old: &str, _new: &str, _target_open: bool) -> Result<(), VfsError> {
        Err(VfsError::ReadOnly)
    }
}
