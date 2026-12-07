use alloc::string::String;
use alloc::vec::Vec;

pub type MountId = u8;

pub const ROOT_MOUNT: MountId = 0;
pub const LOCAL_INODE_BITS: u32 = 24;
pub const LOCAL_INODE_MASK: u32 = (1u32 << LOCAL_INODE_BITS) - 1;

pub fn encode_node(mount_id: MountId, local: u32) -> Result<u32, ()> {
    if local > LOCAL_INODE_MASK {
        return Err(());
    }
    Ok((mount_id as u32) << LOCAL_INODE_BITS | local)
}

pub fn decode_node(node: u32) -> (MountId, u32) {
    ((node >> LOCAL_INODE_BITS) as u8, node & LOCAL_INODE_MASK)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountTableError {
    AlreadyMounted,
    NotMounted,
    Busy,
    InvalidPath,
    TooManyMounts,
    Root,
}

struct MountEntry {
    path: String,
    id: MountId,
}

pub struct MountTable {
    entries: Vec<MountEntry>,
    next_id: MountId,
}

pub fn normalize_path(path: &str) -> Result<String, ()> {
    if path.is_empty() || !path.starts_with('/') {
        return Err(());
    }
    let mut components: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            comp => components.push(comp),
        }
    }
    if components.is_empty() {
        return Ok(String::from("/"));
    }
    let mut result = String::new();
    for comp in &components {
        result.push('/');
        result.push_str(comp);
    }
    Ok(result)
}

impl MountTable {
    pub fn with_root() -> Self {
        let root = MountEntry {
            path: String::from("/"),
            id: ROOT_MOUNT,
        };
        Self {
            entries: alloc::vec![root],
            next_id: 1,
        }
    }

    pub fn add(&mut self, path: &str) -> Result<MountId, MountTableError> {
        let norm = normalize_path(path).map_err(|_| MountTableError::InvalidPath)?;
        if self.entries.iter().any(|e| e.path == norm) {
            return Err(MountTableError::AlreadyMounted);
        }
        if self.next_id == 255 {
            return Err(MountTableError::TooManyMounts);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(MountEntry { path: norm, id });
        self.entries
            .sort_by(|a, b| b.path.len().cmp(&a.path.len()));
        Ok(id)
    }

    pub fn remove(&mut self, path: &str) -> Result<(), MountTableError> {
        let norm = normalize_path(path).map_err(|_| MountTableError::InvalidPath)?;
        if norm == "/" {
            return Err(MountTableError::Root);
        }
        if self.has_child_mounts_norm(&norm) {
            return Err(MountTableError::Busy);
        }
        let pos = self
            .entries
            .iter()
            .position(|e| e.path == norm)
            .ok_or(MountTableError::NotMounted)?;
        self.entries.remove(pos);
        Ok(())
    }

    pub fn resolve(&self, path: &str) -> Option<(MountId, String)> {
        let norm = normalize_path(path).ok()?;
        for entry in &self.entries {
            if entry.path == norm {
                return Some((entry.id, String::from("/")));
            }
            if entry.path == "/" {
                return Some((entry.id, norm));
            }
            let prefix_len = entry.path.len();
            if norm.len() > prefix_len
                && norm.as_bytes().get(prefix_len) == Some(&b'/')
                && norm.starts_with(entry.path.as_str())
            {
                return Some((entry.id, String::from(&norm[prefix_len..])));
            }
        }
        None
    }

    pub fn is_mount_point(&self, path: &str) -> bool {
        let norm = match normalize_path(path) {
            Ok(p) => p,
            Err(_) => return false,
        };
        self.entries.iter().any(|e| e.path == norm)
    }

    pub fn has_child_mounts(&self, path: &str) -> bool {
        let norm = match normalize_path(path) {
            Ok(p) => p,
            Err(_) => return false,
        };
        self.has_child_mounts_norm(&norm)
    }

    fn has_child_mounts_norm(&self, norm: &str) -> bool {
        self.entries.iter().any(|e| {
            if e.path == norm {
                return false;
            }
            if norm == "/" {
                return true;
            }
            let prefix_len = norm.len();
            e.path.len() > prefix_len
                && e.path.as_bytes().get(prefix_len) == Some(&b'/')
                && e.path.starts_with(norm)
        })
    }

    pub fn id_for(&self, path: &str) -> Result<MountId, MountTableError> {
        let norm = normalize_path(path).map_err(|_| MountTableError::InvalidPath)?;
        self.entries
            .iter()
            .find(|e| e.path == norm)
            .map(|e| e.id)
            .ok_or(MountTableError::NotMounted)
    }
}
