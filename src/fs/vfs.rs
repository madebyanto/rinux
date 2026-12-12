use super::mount::{self, MountId, MountTable, MountTableError};
use crate::proc::cred::{self, Credentials};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

pub type NodeId = u32;

pub const O_RDONLY: u32 = 0o0;
pub const O_WRONLY: u32 = 0o1;
pub const O_RDWR: u32 = 0o2;
pub const O_ACCMODE: u32 = 0o3;
pub const O_CREAT: u32 = 0o100;
pub const O_EXCL: u32 = 0o200;
pub const O_TRUNC: u32 = 0o1000;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;
pub const O_DSYNC: u32 = 0o10000;
pub const O_SYNC: u32 = 0o4010000;
pub const O_CLOEXEC: u32 = 0o2000000;
pub const O_NOFOLLOW: u32 = 0o400000;

pub const O_SUPPORTED: u32 = O_ACCMODE
    | O_CREAT
    | O_EXCL
    | O_TRUNC
    | O_APPEND
    | O_NONBLOCK
    | O_DSYNC
    | O_SYNC
    | O_CLOEXEC
    | O_NOFOLLOW;

const MAX_SYMLINK_DEPTH: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileType {
    Regular,
    Directory,
    CharDevice,
    Symlink,
    Socket,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub node: NodeId,
    pub size: u64,
    pub mode: u16,
    pub kind: FileType,
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub node: NodeId,
    pub name: String,
    pub kind: FileType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirCursor {
    pub block: u64,
    pub offset: u16,
}

impl DirCursor {
    pub const fn new() -> Self {
        Self {
            block: 0,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct File {
    pub node: NodeId,
    pub offset: u64,
    pub flags: u32,
}

impl File {
    pub const fn new(node: NodeId) -> Self {
        Self {
            node,
            offset: 0,
            flags: 0,
        }
    }

    pub const fn with_flags(node: NodeId, flags: u32) -> Self {
        Self {
            node,
            offset: 0,
            flags,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsError {
    NotMounted,
    NotFound,
    NotDirectory,
    NotFile,
    AlreadyExists,
    NotEmpty,
    Busy,
    InvalidArgument,
    InvalidPath,
    InvalidOffset,
    Corrupt,
    Device,
    Unsupported,
    ReadOnly,
    NoSpace,
    FileTooLarge,
    CrossDevice,
    Permission,
    Access,
    Loop,
    NoSuchDevice,
    NotSocket,
}

pub trait FileSystem: Send {
    fn open(&mut self, path: &str) -> Result<NodeId, VfsError>;

    fn open_with_flags(
        &mut self,
        path: &str,
        flags: u32,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, VfsError> {
        let _ = (flags, mode, owner);
        self.open(path)
    }

    fn mkdir(&mut self, path: &str, mode: u16, owner: (u32, u32)) -> Result<NodeId, VfsError> {
        let _ = (path, mode, owner);
        Err(VfsError::Unsupported)
    }

    fn create_socket(
        &mut self,
        path: &str,
        mode: u16,
        owner: (u32, u32),
    ) -> Result<NodeId, VfsError> {
        let _ = (path, mode, owner);
        Err(VfsError::Unsupported)
    }

    fn rmdir(&mut self, path: &str) -> Result<(), VfsError> {
        let _ = path;
        Err(VfsError::Unsupported)
    }

    fn unlink(&mut self, path: &str, still_open: bool) -> Result<NodeId, VfsError> {
        let _ = (path, still_open);
        Err(VfsError::Unsupported)
    }

    fn rename(
        &mut self,
        old_path: &str,
        new_path: &str,
        target_open: bool,
    ) -> Result<(), VfsError> {
        let _ = (old_path, new_path, target_open);
        Err(VfsError::Unsupported)
    }

    fn release_unlinked(&mut self, node: NodeId) -> Result<(), VfsError> {
        let _ = node;
        Ok(())
    }

    fn symlink(&mut self, path: &str, target: &str, owner: (u32, u32)) -> Result<NodeId, VfsError> {
        let _ = (path, target, owner);
        Err(VfsError::Unsupported)
    }

    fn link(&mut self, oldpath: &str, newpath: &str) -> Result<(), VfsError> {
        let _ = (oldpath, newpath);
        Err(VfsError::Unsupported)
    }

    fn readlink(&mut self, node: NodeId, buf: &mut [u8]) -> Result<usize, VfsError> {
        let _ = (node, buf);
        Err(VfsError::InvalidArgument)
    }

    fn chmod(&mut self, node: NodeId, mode: u16) -> Result<(), VfsError> {
        let _ = (node, mode);
        Err(VfsError::Unsupported)
    }

    fn chown(&mut self, node: NodeId, uid: Option<u32>, gid: Option<u32>) -> Result<(), VfsError> {
        let _ = (node, uid, gid);
        Err(VfsError::Unsupported)
    }

    fn utimens(
        &mut self,
        node: NodeId,
        atime: Option<u32>,
        mtime: Option<u32>,
    ) -> Result<(), VfsError> {
        let _ = (node, atime, mtime);
        Err(VfsError::Unsupported)
    }

    fn stat(&mut self, node: NodeId) -> Result<Stat, VfsError>;
    fn read(&mut self, node: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError>;
    fn write(&mut self, node: NodeId, offset: u64, buffer: &[u8]) -> Result<usize, VfsError>;
    fn truncate(&mut self, node: NodeId, size: u64) -> Result<(), VfsError>;
    fn readdir(
        &mut self,
        node: NodeId,
        cursor: &mut DirCursor,
    ) -> Result<Option<DirEntry>, VfsError>;

    fn sync(&mut self) -> Result<(), VfsError> {
        Ok(())
    }
}

fn from_mte(e: MountTableError) -> VfsError {
    match e {
        MountTableError::AlreadyMounted | MountTableError::Root => VfsError::Busy,
        MountTableError::NotMounted => VfsError::NotMounted,
        MountTableError::Busy => VfsError::Busy,
        MountTableError::InvalidPath => VfsError::InvalidPath,
        MountTableError::TooManyMounts => VfsError::NoSpace,
    }
}

fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => String::from("/"),
        Some(index) => String::from(&path[..index]),
        None => String::from("/"),
    }
}

fn access_mask_for(flags: u32) -> u8 {
    let mut mask = match flags & O_ACCMODE {
        O_RDONLY => cred::MAY_READ,
        O_WRONLY => cred::MAY_WRITE,
        O_RDWR => cred::MAY_READ | cred::MAY_WRITE,
        _ => 0,
    };
    if flags & O_TRUNC != 0 {
        mask |= cred::MAY_WRITE;
    }
    mask
}

fn chown_on(
    fs: &mut Box<dyn FileSystem>,
    node: NodeId,
    uid: Option<u32>,
    gid: Option<u32>,
    cred: &Credentials,
) -> Result<(), VfsError> {
    let stat = fs.stat(node)?;
    if !cred.can_chown(stat.uid, stat.gid, uid, gid) {
        return Err(VfsError::Access);
    }
    let changed_uid = uid.map(|u| u != stat.uid).unwrap_or(false);
    let changed_gid = gid.map(|g| g != stat.gid).unwrap_or(false);
    let sanitized_mode = cred::sanitize_chown_mode(stat.mode, changed_uid, changed_gid);
    if sanitized_mode != stat.mode {
        fs.chmod(node, sanitized_mode & 0o7777)?;
    }
    fs.chown(node, uid, gid)
}

fn can_utimens(cred: &Credentials, stat: &Stat) -> bool {
    cred.euid == cred::ROOT_UID
        || cred.euid == stat.uid
        || cred.check_access(stat.mode, stat.uid, stat.gid, cred::MAY_WRITE, false)
}

pub struct Vfs {
    mount_table: MountTable,
    filesystems: BTreeMap<MountId, Box<dyn FileSystem>>,
    open_nodes: BTreeMap<NodeId, u32>,
}

impl Vfs {
    pub fn new(root: Box<dyn FileSystem>) -> Self {
        let mut filesystems = BTreeMap::new();
        filesystems.insert(mount::ROOT_MOUNT, root);
        Self {
            mount_table: MountTable::with_root(),
            filesystems,
            open_nodes: BTreeMap::new(),
        }
    }

    pub fn add_mount(&mut self, path: &str, fs: Box<dyn FileSystem>) -> Result<MountId, VfsError> {
        let id = self.mount_table.add(path).map_err(from_mte)?;
        self.filesystems.insert(id, fs);
        Ok(id)
    }

    pub fn remove_mount(&mut self, path: &str) -> Result<(), VfsError> {
        let id = self.mount_table.id_for(path).map_err(from_mte)?;
        let busy = self
            .open_nodes
            .keys()
            .any(|&node| mount::decode_node(node).0 == id);
        if busy {
            return Err(VfsError::Busy);
        }
        self.mount_table.remove(path).map_err(from_mte)?;
        self.filesystems.remove(&id);
        Ok(())
    }

    pub fn is_mount_point(&self, path: &str) -> bool {
        self.mount_table.is_mount_point(path)
    }

    pub fn retain(&mut self, node: NodeId) {
        let count = self.open_nodes.entry(node).or_insert(0);
        *count = count.saturating_add(1);
    }

    pub fn close(&mut self, node: NodeId) -> Result<(), VfsError> {
        let remaining = match self.open_nodes.get_mut(&node) {
            Some(count) => {
                *count = count.saturating_sub(1);
                *count
            }
            None => return Ok(()),
        };
        if remaining == 0 {
            self.open_nodes.remove(&node);
            let (mount_id, local) = mount::decode_node(node);
            if let Some(fs) = self.filesystems.get_mut(&mount_id) {
                fs.release_unlinked(local)?;
            }
        }
        Ok(())
    }

    pub fn open_count(&self, node: NodeId) -> u32 {
        self.open_nodes.get(&node).copied().unwrap_or(0)
    }

    fn stat_path_raw(&mut self, path: &str) -> Result<Stat, VfsError> {
        let (mount_id, rel) = self.mount_table.resolve(path).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let node = fs.open(&rel)?;
        fs.stat(node)
    }

    fn check_dir_exec(&mut self, path: &str, cred: &Credentials) -> Result<(), VfsError> {
        if cred.euid == cred::ROOT_UID {
            return Ok(());
        }
        let stat = self.stat_path_raw(path)?;
        if stat.kind != FileType::Directory {
            return Err(VfsError::NotDirectory);
        }
        if cred.check_access(stat.mode, stat.uid, stat.gid, cred::MAY_EXEC, false) {
            Ok(())
        } else {
            Err(VfsError::Access)
        }
    }

    fn check_parent_write_exec(&mut self, child_path: &str, cred: &Credentials) -> Result<(), VfsError> {
        if cred.euid == cred::ROOT_UID {
            return Ok(());
        }
        let parent_path = parent_of(child_path);
        let stat = self.stat_path_raw(&parent_path)?;
        if cred.check_access(
            stat.mode,
            stat.uid,
            stat.gid,
            cred::MAY_WRITE | cred::MAY_EXEC,
            false,
        ) {
            Ok(())
        } else {
            Err(VfsError::Access)
        }
    }

    fn check_unlink_permission(
        &mut self,
        child_path: &str,
        entry_uid: u32,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        let parent_path = parent_of(child_path);
        let stat = self.stat_path_raw(&parent_path)?;
        if cred.euid != cred::ROOT_UID
            && !cred.check_access(
                stat.mode,
                stat.uid,
                stat.gid,
                cred::MAY_WRITE | cred::MAY_EXEC,
                false,
            )
        {
            return Err(VfsError::Access);
        }
        if !cred.can_delete_in_sticky_dir(stat.mode, stat.uid, entry_uid) {
            return Err(VfsError::Permission);
        }
        Ok(())
    }

    fn walk_path(
        &mut self,
        path: &str,
        follow_final: bool,
        cred: &Credentials,
    ) -> Result<String, VfsError> {
        let mut pending: Vec<String> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        pending.reverse();
        let mut resolved: Vec<String> = Vec::new();
        let mut depth: u32 = 0;
        while let Some(component) = pending.pop() {
            if component == "." {
                continue;
            }
            if component == ".." {
                resolved.pop();
                continue;
            }
            let is_final = pending.is_empty();
            if !follow_final && is_final {
                resolved.push(component);
                continue;
            }
            let mut current_dir = String::from("/");
            for part in resolved.iter() {
                current_dir.push_str(part);
                current_dir.push('/');
            }
            if current_dir.len() > 1 {
                current_dir.pop();
            }
            self.check_dir_exec(&current_dir, cred)?;
            let mut candidate = String::from("/");
            for part in resolved.iter() {
                candidate.push_str(part);
                candidate.push('/');
            }
            candidate.push_str(&component);
            let stat_result = {
                match self.mount_table.resolve(&candidate) {
                    Some((mount_id, rel)) => match self.filesystems.get_mut(&mount_id) {
                        Some(fs) => match fs.open(&rel) {
                            Ok(node) => fs.stat(node).ok().map(|s| s.kind),
                            Err(VfsError::NotFound) => None,
                            Err(e) => return Err(e),
                        },
                        None => None,
                    },
                    None => None,
                }
            };
            if stat_result == Some(FileType::Symlink) {
                if depth >= MAX_SYMLINK_DEPTH {
                    return Err(VfsError::Loop);
                }
                depth += 1;
                let target = {
                    let (mount_id, rel) = self
                        .mount_table
                        .resolve(&candidate)
                        .ok_or(VfsError::NotFound)?;
                    let fs = self
                        .filesystems
                        .get_mut(&mount_id)
                        .ok_or(VfsError::NotMounted)?;
                    let node = fs.open(&rel)?;
                    let mut buf = alloc::vec![0u8; 4096];
                    let n = fs.readlink(node, &mut buf)?;
                    core::str::from_utf8(&buf[..n])
                        .map_err(|_| VfsError::Corrupt)?
                        .to_string()
                };
                if target.starts_with('/') {
                    resolved.clear();
                }
                let mut new_parts: Vec<String> = target
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                new_parts.reverse();
                pending.extend(new_parts);
            } else {
                resolved.push(component);
            }
        }
        let mut result = String::from("/");
        for (idx, part) in resolved.iter().enumerate() {
            if idx > 0 {
                result.push('/');
            }
            result.push_str(part);
        }
        Ok(result)
    }

    pub fn open(&mut self, path: &str, cred: &Credentials) -> Result<File, VfsError> {
        let resolved = self.walk_path(path, true, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let local = fs.open(&rel)?;
        if fs.stat(local)?.kind == FileType::Socket {
            return Err(VfsError::NoSuchDevice);
        }
        let global = mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)?;
        self.retain(global);
        Ok(File::new(global))
    }

    pub fn create_socket(
        &mut self,
        path: &str,
        mode: u16,
        cred: &Credentials,
    ) -> Result<NodeId, VfsError> {
        if path.is_empty() || path.ends_with('/') {
            return Err(VfsError::NotFound);
        }
        let resolved = self.walk_path(path, false, cred)?;
        if self.mount_table.is_mount_point(&resolved) {
            return Err(VfsError::AlreadyExists);
        }
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        match self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .open(&rel)
        {
            Ok(_) => return Err(VfsError::AlreadyExists),
            Err(VfsError::NotFound) => {}
            Err(error) => return Err(error),
        }
        self.check_parent_write_exec(&resolved, cred)?;
        let owner = (cred.euid, cred.egid);
        let local = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .create_socket(&rel, mode, owner)?;
        let global = mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)?;
        self.retain(global);
        Ok(global)
    }

    pub fn lookup_socket(&mut self, path: &str, cred: &Credentials) -> Result<NodeId, VfsError> {
        let resolved = self.walk_path(path, true, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let local = fs.open(&rel)?;
        let stat = fs.stat(local)?;
        if !cred.check_access(stat.mode, stat.uid, stat.gid, cred::MAY_WRITE, false) {
            return Err(VfsError::Access);
        }
        if stat.kind != FileType::Socket {
            return Err(VfsError::NotSocket);
        }
        mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)
    }

    pub fn open_with_flags(
        &mut self,
        path: &str,
        flags: u32,
        mode: u16,
        cred: &Credentials,
    ) -> Result<File, VfsError> {
        let follow_final = flags & O_NOFOLLOW == 0;
        let resolved = self.walk_path(path, follow_final, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let existing = {
            let fs = self
                .filesystems
                .get_mut(&mount_id)
                .ok_or(VfsError::NotMounted)?;
            match fs.open(&rel) {
                Ok(node) => Some(fs.stat(node)?),
                Err(VfsError::NotFound) => None,
                Err(e) => return Err(e),
            }
        };
        match existing {
            Some(stat) => {
                if stat.kind == FileType::Socket && flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL
                {
                    return Err(VfsError::AlreadyExists);
                }
                let mask = access_mask_for(flags);
                if !cred.check_access(stat.mode, stat.uid, stat.gid, mask, false) {
                    return Err(VfsError::Access);
                }
                if stat.kind == FileType::Socket {
                    return Err(VfsError::NoSuchDevice);
                }
            }
            None => {
                if flags & O_CREAT == 0 {
                    return Err(VfsError::NotFound);
                }
                self.check_parent_write_exec(&resolved, cred)?;
            }
        }
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let owner = (cred.euid, cred.egid);
        let local = fs.open_with_flags(&rel, flags & !O_NOFOLLOW, mode, owner)?;
        if !follow_final {
            if let Ok(s) = fs.stat(local) {
                if s.kind == FileType::Symlink {
                    return Err(VfsError::Loop);
                }
            }
        }
        let global = mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)?;
        self.retain(global);
        Ok(File::with_flags(global, flags))
    }

    pub fn root_node(&mut self) -> Result<NodeId, VfsError> {
        let local = self
            .filesystems
            .get_mut(&mount::ROOT_MOUNT)
            .ok_or(VfsError::NotMounted)?
            .open("/")?;
        mount::encode_node(mount::ROOT_MOUNT, local).map_err(|_| VfsError::Unsupported)
    }

    pub fn stat(&mut self, path: &str, cred: &Credentials) -> Result<Stat, VfsError> {
        let resolved = self.walk_path(path, true, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let local = fs.open(&rel)?;
        let mut s = fs.stat(local)?;
        s.node = mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)?;
        Ok(s)
    }

    pub fn lstat(&mut self, path: &str, cred: &Credentials) -> Result<Stat, VfsError> {
        let resolved = self.walk_path(path, false, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let local = fs.open(&rel)?;
        let mut s = fs.stat(local)?;
        s.node = mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)?;
        Ok(s)
    }

    pub fn readlink_path(&mut self, path: &str, cred: &Credentials) -> Result<Vec<u8>, VfsError> {
        let resolved = self.walk_path(path, false, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let local = fs.open(&rel)?;
        let s = fs.stat(local)?;
        if s.kind != FileType::Symlink {
            return Err(VfsError::InvalidArgument);
        }
        let mut buf = alloc::vec![0u8; 4096];
        let n = fs.readlink(local, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn symlink(
        &mut self,
        target: &str,
        linkpath: &str,
        cred: &Credentials,
    ) -> Result<NodeId, VfsError> {
        let resolved = self.walk_path(linkpath, false, cred)?;
        if self.mount_table.is_mount_point(&resolved) {
            return Err(VfsError::Busy);
        }
        self.check_parent_write_exec(&resolved, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let owner = (cred.euid, cred.egid);
        let local = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .symlink(&rel, target, owner)?;
        mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)
    }

    pub fn link(
        &mut self,
        oldpath: &str,
        newpath: &str,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        let old_resolved = self.walk_path(oldpath, true, cred)?;
        let new_resolved = self.walk_path(newpath, false, cred)?;
        if self.mount_table.is_mount_point(&new_resolved) {
            return Err(VfsError::Busy);
        }
        self.check_parent_write_exec(&new_resolved, cred)?;
        let (old_mount, old_rel) = self
            .mount_table
            .resolve(&old_resolved)
            .ok_or(VfsError::NotMounted)?;
        let (new_mount, new_rel) = self
            .mount_table
            .resolve(&new_resolved)
            .ok_or(VfsError::NotMounted)?;
        if old_mount != new_mount {
            return Err(VfsError::CrossDevice);
        }
        self.filesystems
            .get_mut(&old_mount)
            .ok_or(VfsError::NotMounted)?
            .link(&old_rel, &new_rel)
    }

    #[allow(dead_code)]
    pub fn stat_node(&mut self, node: NodeId) -> Result<Stat, VfsError> {
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let mut s = fs.stat(local)?;
        s.node = node;
        Ok(s)
    }

    pub fn read_at(
        &mut self,
        node: NodeId,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, VfsError> {
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let stat = fs.stat(local)?;
        match stat.kind {
            FileType::Regular => {
                if offset >= stat.size { return Ok(0); }
                let remaining = (stat.size - offset) as usize;
                let limit = buffer.len().min(remaining);
                fs.read(local, offset, &mut buffer[..limit])
            }
            FileType::CharDevice => fs.read(local, offset, buffer),
            _ => Err(VfsError::NotFile),
        }
    }

    #[allow(dead_code)]
    pub fn read(&mut self, file: &mut File, buffer: &mut [u8]) -> Result<usize, VfsError> {
        let count = self.read_at(file.node, file.offset, buffer)?;
        file.offset += count as u64;
        Ok(count)
    }

    pub fn write_at(
        &mut self,
        node: NodeId,
        offset: u64,
        buffer: &[u8],
    ) -> Result<usize, VfsError> {
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let stat = fs.stat(local)?;
        match stat.kind {
            FileType::Regular | FileType::CharDevice => fs.write(local, offset, buffer),
            _ => Err(VfsError::NotFile),
        }
    }

    #[allow(dead_code)]
    pub fn write(&mut self, file: &mut File, buffer: &[u8]) -> Result<usize, VfsError> {
        let count = self.write_at(file.node, file.offset, buffer)?;
        file.offset += count as u64;
        Ok(count)
    }

    pub fn append(&mut self, file: &mut File, buffer: &[u8]) -> Result<(usize, u64), VfsError> {
        let (mount_id, local) = mount::decode_node(file.node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let stat = fs.stat(local)?;
        if !matches!(stat.kind, FileType::Regular | FileType::CharDevice) {
            return Err(VfsError::NotFile);
        }
        let count = fs.write(local, stat.size, buffer)?;
        let end = stat.size + count as u64;
        file.offset = end;
        Ok((count, end))
    }

    pub fn truncate(&mut self, node: NodeId, size: u64) -> Result<(), VfsError> {
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let stat = fs.stat(local)?;
        if stat.kind != FileType::Regular {
            return Err(VfsError::NotFile);
        }
        fs.truncate(local, size)
    }

    pub fn truncate_path(
        &mut self,
        path: &str,
        size: u64,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        let resolved = self.walk_path(path, true, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let local = {
            let fs = self
                .filesystems
                .get_mut(&mount_id)
                .ok_or(VfsError::NotMounted)?;
            let node = fs.open(&rel)?;
            let stat = fs.stat(node)?;
            if !cred.check_access(stat.mode, stat.uid, stat.gid, cred::MAY_WRITE, false) {
                return Err(VfsError::Access);
            }
            node
        };
        let global = mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)?;
        self.truncate(global, size)
    }

    pub fn chmod(&mut self, path: &str, mode: u16, cred: &Credentials) -> Result<(), VfsError> {
        let resolved = self.walk_path(path, true, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let node = fs.open(&rel)?;
        let stat = fs.stat(node)?;
        if !cred.can_chmod(stat.uid) {
            return Err(VfsError::Access);
        }
        let sanitized = cred.sanitize_chmod_mode(mode, stat.gid);
        fs.chmod(node, sanitized)
    }

    pub fn chmod_node(&mut self, node: NodeId, mode: u16, cred: &Credentials) -> Result<(), VfsError> {
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let stat = fs.stat(local)?;
        if !cred.can_chmod(stat.uid) {
            return Err(VfsError::Access);
        }
        let sanitized = cred.sanitize_chmod_mode(mode, stat.gid);
        fs.chmod(local, sanitized)
    }

    fn chown_at(
        &mut self,
        path: &str,
        uid: Option<u32>,
        gid: Option<u32>,
        cred: &Credentials,
        follow: bool,
    ) -> Result<(), VfsError> {
        let resolved = self.walk_path(path, follow, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let node = fs.open(&rel)?;
        chown_on(fs, node, uid, gid, cred)
    }

    pub fn chown(
        &mut self,
        path: &str,
        uid: Option<u32>,
        gid: Option<u32>,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        self.chown_at(path, uid, gid, cred, true)
    }

    pub fn lchown(
        &mut self,
        path: &str,
        uid: Option<u32>,
        gid: Option<u32>,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        self.chown_at(path, uid, gid, cred, false)
    }

    pub fn chown_node(
        &mut self,
        node: NodeId,
        uid: Option<u32>,
        gid: Option<u32>,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        chown_on(fs, local, uid, gid, cred)
    }

    pub fn utimens(
        &mut self,
        path: &str,
        atime: Option<u32>,
        mtime: Option<u32>,
        cred: &Credentials,
        follow: bool,
    ) -> Result<(), VfsError> {
        if atime.is_none() && mtime.is_none() {
            return Ok(());
        }
        let resolved = self.walk_path(path, follow, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let node = fs.open(&rel)?;
        let stat = fs.stat(node)?;
        if !can_utimens(cred, &stat) {
            return Err(VfsError::Access);
        }
        fs.utimens(node, atime, mtime)
    }

    pub fn utimens_node(
        &mut self,
        node: NodeId,
        atime: Option<u32>,
        mtime: Option<u32>,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        if atime.is_none() && mtime.is_none() {
            return Ok(());
        }
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        let stat = fs.stat(local)?;
        if !can_utimens(cred, &stat) {
            return Err(VfsError::Access);
        }
        fs.utimens(local, atime, mtime)
    }

    pub fn sync(&mut self) -> Result<(), VfsError> {
        for fs in self.filesystems.values_mut() {
            fs.sync()?;
        }
        Ok(())
    }

    pub fn readdir(
        &mut self,
        node: NodeId,
        cursor: &mut DirCursor,
    ) -> Result<Option<DirEntry>, VfsError> {
        let (mount_id, local) = mount::decode_node(node);
        let fs = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?;
        match fs.readdir(local, cursor)? {
            None => Ok(None),
            Some(mut entry) => {
                entry.node = mount::encode_node(mount_id, entry.node)
                    .map_err(|_| VfsError::Unsupported)?;
                Ok(Some(entry))
            }
        }
    }

    pub fn seek(&mut self, file: &mut File, offset: i64, whence: u8) -> Result<u64, VfsError> {
        let base = match whence {
            0 => 0i64,
            1 => file.offset as i64,
            2 => {
                let (mount_id, local) = mount::decode_node(file.node);
                let fs = self
                    .filesystems
                    .get_mut(&mount_id)
                    .ok_or(VfsError::NotMounted)?;
                fs.stat(local)?.size as i64
            }
            _ => return Err(VfsError::InvalidOffset),
        };
        let target = base.checked_add(offset).ok_or(VfsError::InvalidOffset)?;
        if target < 0 {
            return Err(VfsError::InvalidOffset);
        }
        file.offset = target as u64;
        Ok(file.offset)
    }

    pub fn mkdir(&mut self, path: &str, mode: u16, cred: &Credentials) -> Result<NodeId, VfsError> {
        let resolved = self.walk_path(path, false, cred)?;
        self.check_parent_write_exec(&resolved, cred)?;
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let owner = (cred.euid, cred.egid);
        let local = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .mkdir(&rel, mode, owner)?;
        mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)
    }

    pub fn rmdir(&mut self, path: &str, cred: &Credentials) -> Result<(), VfsError> {
        let resolved = self.walk_path(path, false, cred)?;
        if self.mount_table.is_mount_point(&resolved) {
            return Err(VfsError::Busy);
        }
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let target_uid = {
            let fs = self
                .filesystems
                .get_mut(&mount_id)
                .ok_or(VfsError::NotMounted)?;
            let node = fs.open(&rel)?;
            fs.stat(node)?.uid
        };
        self.check_unlink_permission(&resolved, target_uid, cred)?;
        self.filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .rmdir(&rel)
    }

    pub fn unlink(&mut self, path: &str, cred: &Credentials) -> Result<NodeId, VfsError> {
        let resolved = self.walk_path(path, false, cred)?;
        if self.mount_table.is_mount_point(&resolved) {
            return Err(VfsError::Busy);
        }
        let (mount_id, rel) = self.mount_table.resolve(&resolved).ok_or(VfsError::NotMounted)?;
        let local = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .open(&rel)?;
        let target_uid = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .stat(local)?
            .uid;
        self.check_unlink_permission(&resolved, target_uid, cred)?;
        let global = mount::encode_node(mount_id, local).map_err(|_| VfsError::Unsupported)?;
        let still_open = self.open_count(global) > 0;
        let unlinked_local = self
            .filesystems
            .get_mut(&mount_id)
            .ok_or(VfsError::NotMounted)?
            .unlink(&rel, still_open)?;
        mount::encode_node(mount_id, unlinked_local).map_err(|_| VfsError::Unsupported)
    }

    pub fn rename(
        &mut self,
        old_path: &str,
        new_path: &str,
        cred: &Credentials,
    ) -> Result<(), VfsError> {
        let old_resolved = self.walk_path(old_path, false, cred)?;
        let new_resolved = self.walk_path(new_path, false, cred)?;
        if self.mount_table.is_mount_point(&old_resolved)
            || self.mount_table.is_mount_point(&new_resolved)
        {
            return Err(VfsError::Busy);
        }
        let (old_mount, old_rel) = self
            .mount_table
            .resolve(&old_resolved)
            .ok_or(VfsError::NotMounted)?;
        let (new_mount, new_rel) = self
            .mount_table
            .resolve(&new_resolved)
            .ok_or(VfsError::NotMounted)?;
        if old_mount != new_mount {
            return Err(VfsError::CrossDevice);
        }
        let old_uid = {
            let fs = self
                .filesystems
                .get_mut(&old_mount)
                .ok_or(VfsError::NotMounted)?;
            let node = fs.open(&old_rel)?;
            fs.stat(node)?.uid
        };
        self.check_unlink_permission(&old_resolved, old_uid, cred)?;
        self.check_parent_write_exec(&new_resolved, cred)?;
        let target_local = match self
            .filesystems
            .get_mut(&old_mount)
            .ok_or(VfsError::NotMounted)?
            .open(&new_rel)
        {
            Ok(node) => Some(node),
            Err(VfsError::NotFound) => None,
            Err(e) => return Err(e),
        };
        let target_open = target_local
            .and_then(|local| mount::encode_node(old_mount, local).ok())
            .map(|global| self.open_count(global) > 0)
            .unwrap_or(false);
        self.filesystems
            .get_mut(&old_mount)
            .ok_or(VfsError::NotMounted)?
            .rename(&old_rel, &new_rel, target_open)
    }
}

impl core::fmt::Display for VfsError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            VfsError::NotMounted => write!(formatter, "filesystem not mounted"),
            VfsError::NotFound => write!(formatter, "not found"),
            VfsError::NotDirectory => write!(formatter, "not a directory"),
            VfsError::NotFile => write!(formatter, "not a regular file"),
            VfsError::AlreadyExists => write!(formatter, "already exists"),
            VfsError::NotEmpty => write!(formatter, "directory not empty"),
            VfsError::Busy => write!(formatter, "resource busy"),
            VfsError::InvalidArgument => write!(formatter, "invalid argument"),
            VfsError::InvalidPath => write!(formatter, "invalid path"),
            VfsError::InvalidOffset => write!(formatter, "invalid file offset"),
            VfsError::Corrupt => write!(formatter, "corrupt filesystem"),
            VfsError::Device => write!(formatter, "block device error"),
            VfsError::Unsupported => write!(formatter, "unsupported filesystem feature"),
            VfsError::ReadOnly => write!(formatter, "filesystem is read-only"),
            VfsError::NoSpace => write!(formatter, "no space left on device"),
            VfsError::FileTooLarge => write!(formatter, "file too large"),
            VfsError::CrossDevice => write!(formatter, "cross-device operation"),
            VfsError::Permission => write!(formatter, "operation not permitted"),
            VfsError::Access => write!(formatter, "permission denied"),
            VfsError::Loop => write!(formatter, "too many symbolic links"),
            VfsError::NoSuchDevice => write!(formatter, "no such device or address"),
            VfsError::NotSocket => write!(formatter, "not a socket"),
        }
    }
}
