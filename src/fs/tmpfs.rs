use super::vfs::{
    DirCursor, DirEntry, FileSystem, FileType, NodeId, Stat, VfsError, O_CREAT, O_EXCL, O_TRUNC,
};
use crate::syscall::abi::S_IFSOCK;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

type InodeId = NodeId;

const ROOT_INO: InodeId = 1;
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

struct TmpInode {
    mode: u16,
    uid: u32,
    gid: u32,
    kind: FileType,
    data: Vec<u8>,
    entries: Vec<(String, InodeId)>,
    parent: InodeId,
    nlink: u32,
    unlinked: bool,
    atime: u32,
    mtime: u32,
}

pub struct TmpFs {
    inodes: BTreeMap<InodeId, TmpInode>,
    next_id: InodeId,
}

impl TmpFs {
    pub fn new() -> Self {
        Self::new_with_root_mode(0o755)
    }

    pub fn new_with_root_mode(mode: u16) -> Self {
        let mut inodes = BTreeMap::new();
        inodes.insert(ROOT_INO, TmpInode {
            mode,
            uid: 0,
            gid: 0,
            kind: FileType::Directory,
            data: Vec::new(),
            entries: Vec::new(),
            parent: ROOT_INO,
            nlink: 2,
            unlinked: false,
            atime: 0,
            mtime: 0,
        });
        Self { inodes, next_id: 2 }
    }

    fn alloc(&mut self) -> InodeId {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        if self.next_id == 0 { self.next_id = 2; }
        id
    }

    fn segs(path: &str) -> Vec<String> {
        path.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).map(String::from).collect()
    }

    fn walk(&self, components: &[String]) -> Result<InodeId, VfsError> {
        let mut cur = ROOT_INO;
        for seg in components {
            let dir = self.inodes.get(&cur).ok_or(VfsError::Corrupt)?;
            if dir.kind != FileType::Directory { return Err(VfsError::NotDirectory); }
            cur = dir.entries.iter().find(|(n, _)| n == seg).map(|(_, id)| *id).ok_or(VfsError::NotFound)?;
        }
        Ok(cur)
    }

    fn walk_parent<'p>(&self, segs: &'p [String]) -> Result<(InodeId, &'p str), VfsError> {
        if segs.is_empty() { return Err(VfsError::InvalidPath); }
        let parent_ino = self.walk(&segs[..segs.len() - 1])?;
        Ok((parent_ino, segs.last().unwrap().as_str()))
    }

    #[allow(dead_code)]
    pub fn times(&self, node: NodeId) -> Option<(u32, u32)> {
        self.inodes.get(&node).map(|inode| (inode.atime, inode.mtime))
    }
}

impl FileSystem for TmpFs {
    fn open(&mut self, path: &str) -> Result<NodeId, VfsError> {
        if path == "/" { return Ok(ROOT_INO); }
        self.walk(&Self::segs(path))
    }

    fn open_with_flags(
        &mut self,
        path: &str,
        flags: u32,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, VfsError> {
        let segs = Self::segs(path);
        match self.walk(&segs) {
            Ok(ino) => {
                if flags & O_EXCL != 0 && flags & O_CREAT != 0 {
                    return Err(VfsError::AlreadyExists);
                }
                if flags & O_TRUNC != 0 {
                    if let Some(inode) = self.inodes.get_mut(&ino) {
                        if inode.kind == FileType::Regular { inode.data.clear(); }
                    }
                }
                Ok(ino)
            }
            Err(VfsError::NotFound) if flags & O_CREAT != 0 => {
                if segs.is_empty() { return Err(VfsError::InvalidPath); }
                let (parent_ino, name) = self.walk_parent(&segs)?;
                {
                    let parent = self.inodes.get(&parent_ino).ok_or(VfsError::NotFound)?;
                    if parent.kind != FileType::Directory { return Err(VfsError::NotDirectory); }
                }
                let ino = self.alloc();
                let name = String::from(name);
                self.inodes.insert(ino, TmpInode {
                    mode: mode & 0o7777,
                    uid: owner.0,
                    gid: owner.1,
                    kind: FileType::Regular,
                    data: Vec::new(),
                    entries: Vec::new(),
                    parent: parent_ino,
                    nlink: 1,
                    unlinked: false,
                    atime: 0,
                    mtime: 0,
                });
                self.inodes.get_mut(&parent_ino).unwrap().entries.push((name, ino));
                Ok(ino)
            }
            Err(e) => Err(e),
        }
    }

    fn stat(&mut self, node: NodeId) -> Result<Stat, VfsError> {
        let inode = self.inodes.get(&node).ok_or(VfsError::NotFound)?;
        Ok(Stat {
            node,
            size: inode.data.len() as u64,
            mode: if inode.kind == FileType::Socket {
                inode.mode | S_IFSOCK as u16
            } else {
                inode.mode
            },
            kind: inode.kind,
            uid: inode.uid,
            gid: inode.gid,
        })
    }

    fn chmod(&mut self, node: NodeId, mode: u16) -> Result<(), VfsError> {
        let inode = self.inodes.get_mut(&node).ok_or(VfsError::NotFound)?;
        inode.mode = mode & 0o7777;
        Ok(())
    }

    fn chown(&mut self, node: NodeId, uid: Option<u32>, gid: Option<u32>) -> Result<(), VfsError> {
        let inode = self.inodes.get_mut(&node).ok_or(VfsError::NotFound)?;
        if let Some(uid) = uid {
            inode.uid = uid;
        }
        if let Some(gid) = gid {
            inode.gid = gid;
        }
        Ok(())
    }

    fn utimens(
        &mut self,
        node: NodeId,
        atime: Option<u32>,
        mtime: Option<u32>,
    ) -> Result<(), VfsError> {
        let inode = self.inodes.get_mut(&node).ok_or(VfsError::NotFound)?;
        if let Some(atime) = atime {
            inode.atime = atime;
        }
        if let Some(mtime) = mtime {
            inode.mtime = mtime;
        }
        Ok(())
    }

    fn read(&mut self, node: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
        let inode = self.inodes.get(&node).ok_or(VfsError::NotFound)?;
        if inode.kind != FileType::Regular { return Err(VfsError::NotFile); }
        let start = offset as usize;
        if start >= inode.data.len() { return Ok(0); }
        let end = (start + buffer.len()).min(inode.data.len());
        let count = end - start;
        buffer[..count].copy_from_slice(&inode.data[start..end]);
        Ok(count)
    }

    fn write(&mut self, node: NodeId, offset: u64, buffer: &[u8]) -> Result<usize, VfsError> {
        let inode = self.inodes.get_mut(&node).ok_or(VfsError::NotFound)?;
        if inode.kind != FileType::Regular { return Err(VfsError::NotFile); }
        let start = offset as usize;
        let end = start.checked_add(buffer.len()).ok_or(VfsError::FileTooLarge)?;
        if end > MAX_FILE_BYTES { return Err(VfsError::NoSpace); }
        if end > inode.data.len() { inode.data.resize(end, 0); }
        inode.data[start..end].copy_from_slice(buffer);
        Ok(buffer.len())
    }

    fn truncate(&mut self, node: NodeId, size: u64) -> Result<(), VfsError> {
        let inode = self.inodes.get_mut(&node).ok_or(VfsError::NotFound)?;
        if inode.kind != FileType::Regular { return Err(VfsError::NotFile); }
        let sz = size as usize;
        if sz > MAX_FILE_BYTES { return Err(VfsError::NoSpace); }
        inode.data.resize(sz, 0);
        Ok(())
    }

    fn readdir(&mut self, node: NodeId, cursor: &mut DirCursor) -> Result<Option<DirEntry>, VfsError> {
        let inode = self.inodes.get(&node).ok_or(VfsError::NotFound)?;
        if inode.kind != FileType::Directory { return Err(VfsError::NotDirectory); }
        let parent = inode.parent;
        let entries_snapshot: Vec<(String, InodeId)> = inode.entries.iter().cloned().collect();
        match cursor.offset as usize {
            0 => {
                cursor.offset = 1;
                Ok(Some(DirEntry { node, name: String::from("."), kind: FileType::Directory }))
            }
            1 => {
                cursor.offset = 2;
                Ok(Some(DirEntry { node: parent, name: String::from(".."), kind: FileType::Directory }))
            }
            n => {
                let idx = n - 2;
                if idx >= entries_snapshot.len() { return Ok(None); }
                let (name, child_ino) = &entries_snapshot[idx];
                let kind = self.inodes.get(child_ino).map(|i| i.kind).unwrap_or(FileType::Regular);
                cursor.offset += 1;
                Ok(Some(DirEntry { node: *child_ino, name: name.clone(), kind }))
            }
        }
    }

    fn mkdir(&mut self, path: &str, mode: u16, owner: (u32, u32)) -> Result<NodeId, VfsError> {
        let segs = Self::segs(path);
        if segs.is_empty() { return Err(VfsError::AlreadyExists); }
        let (parent_ino, name) = self.walk_parent(&segs)?;
        {
            let parent = self.inodes.get(&parent_ino).ok_or(VfsError::NotFound)?;
            if parent.kind != FileType::Directory { return Err(VfsError::NotDirectory); }
            if parent.entries.iter().any(|(n, _)| n == name) { return Err(VfsError::AlreadyExists); }
        }
        let ino = self.alloc();
        let name_owned = String::from(name);
        self.inodes.insert(ino, TmpInode {
            mode: mode & 0o7777,
            uid: owner.0,
            gid: owner.1,
            kind: FileType::Directory,
            data: Vec::new(),
            entries: Vec::new(),
            parent: parent_ino,
            nlink: 2,
            unlinked: false,
            atime: 0,
            mtime: 0,
        });
        self.inodes.get_mut(&parent_ino).unwrap().entries.push((name_owned, ino));
        Ok(ino)
    }

    fn create_socket(
        &mut self,
        path: &str,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, VfsError> {
        let segs = Self::segs(path);
        if segs.is_empty() { return Err(VfsError::AlreadyExists); }
        let (parent_ino, name) = self.walk_parent(&segs)?;
        {
            let parent = self.inodes.get(&parent_ino).ok_or(VfsError::NotFound)?;
            if parent.kind != FileType::Directory { return Err(VfsError::NotDirectory); }
            if parent.entries.iter().any(|(n, _)| n == name) { return Err(VfsError::AlreadyExists); }
        }
        let ino = self.alloc();
        let name_owned = String::from(name);
        self.inodes.insert(ino, TmpInode {
            mode: mode & 0o7777,
            uid: owner.0,
            gid: owner.1,
            kind: FileType::Socket,
            data: Vec::new(),
            entries: Vec::new(),
            parent: parent_ino,
            nlink: 1,
            unlinked: false,
            atime: 0,
            mtime: 0,
        });
        self.inodes.get_mut(&parent_ino).unwrap().entries.push((name_owned, ino));
        Ok(ino)
    }

    fn rmdir(&mut self, path: &str) -> Result<(), VfsError> {
        let segs = Self::segs(path);
        if segs.is_empty() { return Err(VfsError::Busy); }
        let ino = self.walk(&segs)?;
        {
            let inode = self.inodes.get(&ino).ok_or(VfsError::NotFound)?;
            if inode.kind != FileType::Directory { return Err(VfsError::NotDirectory); }
            if !inode.entries.is_empty() { return Err(VfsError::NotEmpty); }
        }
        let (parent_ino, name) = self.walk_parent(&segs)?;
        self.inodes.remove(&ino);
        if let Some(parent) = self.inodes.get_mut(&parent_ino) {
            parent.entries.retain(|(n, _)| n != name);
        }
        Ok(())
    }

    fn unlink(&mut self, path: &str, still_open: bool) -> Result<NodeId, VfsError> {
        let segs = Self::segs(path);
        if segs.is_empty() { return Err(VfsError::Permission); }
        let ino = self.walk(&segs)?;
        {
            let inode = self.inodes.get(&ino).ok_or(VfsError::NotFound)?;
            if inode.kind == FileType::Directory { return Err(VfsError::NotFile); }
        }
        let (parent_ino, name) = self.walk_parent(&segs)?;
        if let Some(parent) = self.inodes.get_mut(&parent_ino) {
            parent.entries.retain(|(n, _)| n != name);
        }
        {
            let inode = self.inodes.get_mut(&ino).unwrap();
            inode.nlink = inode.nlink.saturating_sub(1);
            if !still_open && inode.nlink == 0 {
                inode.unlinked = true;
            }
        }
        if !still_open {
            self.inodes.remove(&ino);
        } else {
            let inode = self.inodes.get_mut(&ino).unwrap();
            inode.unlinked = true;
        }
        Ok(ino)
    }

    fn release_unlinked(&mut self, node: NodeId) -> Result<(), VfsError> {
        if let Some(inode) = self.inodes.get(&node) {
            if inode.unlinked { self.inodes.remove(&node); }
        }
        Ok(())
    }

    fn rename(&mut self, old_path: &str, new_path: &str, target_open: bool) -> Result<(), VfsError> {
        let old_segs = Self::segs(old_path);
        let new_segs = Self::segs(new_path);
        if old_segs.is_empty() || new_segs.is_empty() { return Err(VfsError::Permission); }
        let src_ino = self.walk(&old_segs)?;
        let (src_parent, src_name) = self.walk_parent(&old_segs)?;
        let (dst_parent, dst_name) = self.walk_parent(&new_segs)?;
        {
            let p = self.inodes.get(&dst_parent).ok_or(VfsError::NotFound)?;
            if p.kind != FileType::Directory { return Err(VfsError::NotDirectory); }
        }
        let dst_name_owned = String::from(dst_name);
        let src_name_owned = String::from(src_name);
        if let Ok(dst_ino) = self.walk(&new_segs) {
            {
                let src = self.inodes.get(&src_ino).ok_or(VfsError::NotFound)?;
                let dst = self.inodes.get(&dst_ino).ok_or(VfsError::NotFound)?;
                if src.kind == FileType::Directory && dst.kind != FileType::Directory {
                    return Err(VfsError::NotDirectory);
                }
                if src.kind != FileType::Directory && dst.kind == FileType::Directory {
                    return Err(VfsError::NotFile);
                }
                if dst.kind == FileType::Directory && !dst.entries.is_empty() {
                    return Err(VfsError::NotEmpty);
                }
            }
            if let Some(p) = self.inodes.get_mut(&dst_parent) {
                p.entries.retain(|(n, _)| n != &dst_name_owned);
            }
            if !target_open {
                self.inodes.remove(&dst_ino);
            } else if let Some(inode) = self.inodes.get_mut(&dst_ino) {
                inode.unlinked = true;
            }
        }
        if let Some(p) = self.inodes.get_mut(&src_parent) {
            p.entries.retain(|(n, _)| n != &src_name_owned);
        }
        if let Some(p) = self.inodes.get_mut(&dst_parent) {
            p.entries.push((dst_name_owned, src_ino));
        }
        if let Some(inode) = self.inodes.get_mut(&src_ino) {
            inode.parent = dst_parent;
        }
        Ok(())
    }
}
