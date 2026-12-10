use hosttest::cred::Credentials;
use hosttest::fs::mount::{decode_node, encode_node, normalize_path, MountTable, MountTableError, LOCAL_INODE_MASK, ROOT_MOUNT};
use hosttest::fs::vfs::{
    DirCursor, DirEntry, File, FileType, NodeId, Stat, VfsError, FileSystem, Vfs, O_CREAT, O_RDWR,
};

struct MemFs {
    id: u8,
}

impl MemFs {
    fn new(id: u8) -> Self {
        Self { id }
    }
}

impl FileSystem for MemFs {
    fn open(&mut self, path: &str) -> Result<NodeId, VfsError> {
        match path {
            "/" => Ok(2),
            "/file" => Ok(10),
            "/dir" => Ok(20),
            _ => Err(VfsError::NotFound),
        }
    }

    fn stat(&mut self, node: NodeId) -> Result<Stat, VfsError> {
        match node {
            2 => Ok(Stat { node, size: 0, mode: 0o755, kind: FileType::Directory, uid: 0, gid: 0 }),
            10 => Ok(Stat { node, size: 5, mode: 0o644, kind: FileType::Regular, uid: 0, gid: 0 }),
            20 => Ok(Stat { node, size: 0, mode: 0o755, kind: FileType::Directory, uid: 0, gid: 0 }),
            _ => Err(VfsError::NotFound),
        }
    }

    fn read(&mut self, node: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
        if node != 10 {
            return Err(VfsError::NotFile);
        }
        let data: &[u8] = &[self.id, self.id, self.id, self.id, self.id];
        if offset >= data.len() as u64 {
            return Ok(0);
        }
        let start = offset as usize;
        let count = buffer.len().min(data.len() - start);
        buffer[..count].copy_from_slice(&data[start..start + count]);
        Ok(count)
    }

    fn write(&mut self, _node: NodeId, _offset: u64, _buffer: &[u8]) -> Result<usize, VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn truncate(&mut self, _node: NodeId, _size: u64) -> Result<(), VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn readdir(&mut self, node: NodeId, cursor: &mut DirCursor) -> Result<Option<DirEntry>, VfsError> {
        if node != 2 {
            return Err(VfsError::NotDirectory);
        }
        let entries: &[(&str, NodeId, FileType)] = &[
            ("file", 10, FileType::Regular),
            ("dir", 20, FileType::Directory),
        ];
        let idx = cursor.offset as usize;
        if idx >= entries.len() {
            return Ok(None);
        }
        let (name, id, kind) = entries[idx];
        cursor.offset += 1;
        Ok(Some(DirEntry { node: id, name: String::from(name), kind }))
    }
}

#[test]
fn encode_decode_roundtrip() {
    assert_eq!(encode_node(0, 0), Ok(0));
    assert_eq!(encode_node(0, 2), Ok(2));
    assert_eq!(encode_node(1, 2), Ok((1u32 << 24) | 2));
    assert_eq!(decode_node(0), (0, 0));
    assert_eq!(decode_node(2), (0, 2));
    assert_eq!(decode_node((1u32 << 24) | 7), (1, 7));
}

#[test]
fn encode_node_rejects_oversized_local() {
    assert!(encode_node(0, LOCAL_INODE_MASK).is_ok());
    assert!(encode_node(0, LOCAL_INODE_MASK + 1).is_err());
}

#[test]
fn root_mount_encode_is_identity() {
    for inode in [1u32, 2, 100, 0x00FF_FFFF] {
        assert_eq!(encode_node(ROOT_MOUNT, inode), Ok(inode));
        let (mid, local) = decode_node(inode);
        assert_eq!(mid, ROOT_MOUNT);
        assert_eq!(local, inode);
    }
}

#[test]
fn normalize_path_basic() {
    assert_eq!(normalize_path("/"), Ok(String::from("/")));
    assert_eq!(normalize_path("/dev"), Ok(String::from("/dev")));
    assert_eq!(normalize_path("/dev/"), Ok(String::from("/dev")));
    assert_eq!(normalize_path("//dev//null"), Ok(String::from("/dev/null")));
    assert_eq!(normalize_path("/./dev"), Ok(String::from("/dev")));
    assert_eq!(normalize_path("/dev/../etc"), Ok(String::from("/etc")));
    assert_eq!(normalize_path("/dev/../etc/passwd"), Ok(String::from("/etc/passwd")));
    assert_eq!(normalize_path("/.."), Ok(String::from("/")));
    assert_eq!(normalize_path("/../etc"), Ok(String::from("/etc")));
}

#[test]
fn normalize_path_rejects_relative_and_empty() {
    assert!(normalize_path("").is_err());
    assert!(normalize_path("dev").is_err());
    assert!(normalize_path("dev/null").is_err());
}

#[test]
fn mount_table_resolve_root_only() {
    let table = MountTable::with_root();
    let (id, rel) = table.resolve("/").unwrap();
    assert_eq!(id, ROOT_MOUNT);
    assert_eq!(rel, "/");

    let (id, rel) = table.resolve("/dev/null").unwrap();
    assert_eq!(id, ROOT_MOUNT);
    assert_eq!(rel, "/dev/null");
}

#[test]
fn mount_table_resolve_nested_mount() {
    let mut table = MountTable::with_root();
    let dev_id = table.add("/dev").unwrap();

    let (id, rel) = table.resolve("/dev/null").unwrap();
    assert_eq!(id, dev_id);
    assert_eq!(rel, "/null");

    let (id, rel) = table.resolve("/dev").unwrap();
    assert_eq!(id, dev_id);
    assert_eq!(rel, "/");

    let (id, rel) = table.resolve("/etc/passwd").unwrap();
    assert_eq!(id, ROOT_MOUNT);
    assert_eq!(rel, "/etc/passwd");
}

#[test]
fn resolve_does_not_match_prefix_without_separator() {
    let mut table = MountTable::with_root();
    let dev_id = table.add("/dev").unwrap();

    let (id, rel) = table.resolve("/device").unwrap();
    assert_eq!(id, ROOT_MOUNT);
    assert_eq!(rel, "/device");
    let _ = dev_id;
}

#[test]
fn mount_table_add_duplicate_fails() {
    let mut table = MountTable::with_root();
    assert!(matches!(table.add("/"), Err(MountTableError::AlreadyMounted)));
    table.add("/dev").unwrap();
    assert!(matches!(table.add("/dev"), Err(MountTableError::AlreadyMounted)));
}

#[test]
fn mount_table_remove_root_fails() {
    let mut table = MountTable::with_root();
    assert!(matches!(table.remove("/"), Err(MountTableError::Root)));
}

#[test]
fn mount_table_remove_with_child_fails() {
    let mut table = MountTable::with_root();
    table.add("/dev").unwrap();
    table.add("/dev/pts").unwrap();
    assert!(matches!(table.remove("/dev"), Err(MountTableError::Busy)));
}

#[test]
fn mount_table_remove_succeeds_after_child_gone() {
    let mut table = MountTable::with_root();
    table.add("/dev").unwrap();
    let pts_id = table.add("/dev/pts").unwrap();
    table.remove("/dev/pts").unwrap();
    let (id, _) = table.resolve("/dev/pts").unwrap();
    assert_ne!(id, pts_id);
    table.remove("/dev").unwrap();
}

#[test]
fn is_mount_point_checks() {
    let mut table = MountTable::with_root();
    table.add("/dev").unwrap();

    assert!(table.is_mount_point("/"));
    assert!(table.is_mount_point("/dev"));
    assert!(!table.is_mount_point("/etc"));
    assert!(!table.is_mount_point("/dev/null"));
}

#[test]
fn has_child_mounts_checks() {
    let mut table = MountTable::with_root();
    table.add("/dev").unwrap();

    assert!(table.has_child_mounts("/"));
    assert!(!table.has_child_mounts("/dev"));
    assert!(!table.has_child_mounts("/etc"));
}

#[test]
fn vfs_routes_to_correct_filesystem() {
    let root_fs = MemFs::new(0xAA);
    let mnt_fs = MemFs::new(0xBB);
    let mut vfs = Vfs::new(Box::new(root_fs));
    vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    let root_file = vfs.open("/file", &Credentials::root()).unwrap();
    let mnt_file = vfs.open("/mnt/file", &Credentials::root()).unwrap();

    assert_ne!(root_file.node, mnt_file.node);

    let mut buf_root = [0u8; 5];
    let mut buf_mnt = [0u8; 5];
    vfs.read_at(root_file.node, 0, &mut buf_root).unwrap();
    vfs.read_at(mnt_file.node, 0, &mut buf_mnt).unwrap();

    assert!(buf_root.iter().all(|&b| b == 0xAA));
    assert!(buf_mnt.iter().all(|&b| b == 0xBB));
}

#[test]
fn vfs_stat_returns_global_node() {
    let root_fs = MemFs::new(0);
    let mnt_fs = MemFs::new(1);
    let mut vfs = Vfs::new(Box::new(root_fs));
    let mnt_id = vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    let stat = vfs.stat("/mnt/file", &Credentials::root()).unwrap();
    let (decoded_mid, _) = decode_node(stat.node);
    assert_eq!(decoded_mid, mnt_id);
}

#[test]
fn vfs_readdir_encodes_global_nodes() {
    let root_fs = MemFs::new(0);
    let mnt_fs = MemFs::new(1);
    let mut vfs = Vfs::new(Box::new(root_fs));
    let mnt_id = vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    let dir = vfs.open("/mnt", &Credentials::root()).unwrap();
    let mut cursor = DirCursor::new();
    let entry = vfs.readdir(dir.node, &mut cursor).unwrap().unwrap();
    let (mid, _) = decode_node(entry.node);
    assert_eq!(mid, mnt_id);
}

#[test]
fn vfs_rmdir_on_mount_point_is_busy() {
    let root_fs = MemFs::new(0);
    let mnt_fs = MemFs::new(1);
    let mut vfs = Vfs::new(Box::new(root_fs));
    vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    assert!(matches!(vfs.rmdir("/mnt", &Credentials::root()), Err(VfsError::Busy)));
}

#[test]
fn vfs_unlink_on_mount_point_is_busy() {
    let root_fs = MemFs::new(0);
    let mnt_fs = MemFs::new(1);
    let mut vfs = Vfs::new(Box::new(root_fs));
    vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    assert!(matches!(vfs.unlink("/mnt", &Credentials::root()), Err(VfsError::Busy)));
}

#[test]
fn vfs_rename_across_mounts_is_cross_device() {
    let root_fs = MemFs::new(0);
    let mnt_fs = MemFs::new(1);
    let mut vfs = Vfs::new(Box::new(root_fs));
    vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    assert!(matches!(
        vfs.rename("/file", "/mnt/file", &Credentials::root()),
        Err(VfsError::CrossDevice)
    ));
}

#[test]
fn vfs_umount_with_open_file_is_busy() {
    let root_fs = MemFs::new(0);
    let mnt_fs = MemFs::new(1);
    let mut vfs = Vfs::new(Box::new(root_fs));
    vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    let file = vfs.open("/mnt/file", &Credentials::root()).unwrap();
    assert!(matches!(vfs.remove_mount("/mnt"), Err(VfsError::Busy)));
    vfs.close(file.node).unwrap();
    vfs.remove_mount("/mnt").unwrap();
}

#[test]
fn vfs_umount_root_is_busy() {
    let root_fs = MemFs::new(0);
    let mut vfs = Vfs::new(Box::new(root_fs));
    assert!(matches!(vfs.remove_mount("/"), Err(VfsError::Busy)));
}

#[test]
fn vfs_umount_with_child_is_busy() {
    let root_fs = MemFs::new(0);
    let mnt_fs = MemFs::new(1);
    let sub_fs = MemFs::new(2);
    let mut vfs = Vfs::new(Box::new(root_fs));
    vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();
    vfs.add_mount("/mnt/sub", Box::new(sub_fs)).unwrap();

    assert!(matches!(vfs.remove_mount("/mnt"), Err(VfsError::Busy)));
}

#[test]
fn vfs_same_local_inode_on_different_mounts_does_not_collide() {
    let root_fs = MemFs::new(0xAA);
    let mnt_fs = MemFs::new(0xBB);
    let mut vfs = Vfs::new(Box::new(root_fs));
    vfs.add_mount("/mnt", Box::new(mnt_fs)).unwrap();

    let root_root = vfs.stat("/", &Credentials::root()).unwrap();
    let mnt_root = vfs.stat("/mnt", &Credentials::root()).unwrap();

    assert_ne!(root_root.node, mnt_root.node);
    let (_, root_local) = decode_node(root_root.node);
    let (_, mnt_local) = decode_node(mnt_root.node);
    assert_eq!(root_local, mnt_local);
}
