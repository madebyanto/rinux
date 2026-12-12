use super::vfs::{DirCursor, DirEntry, FileSystem, FileType, NodeId, Stat, VfsError};
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone)]
pub struct ProcEntry {
    pub pid: u32,
    pub tgid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub sid: u32,
    pub state_char: u8,
    pub name: [u8; 16],
    pub vm_size_kb: u64,
    pub uid: u32,
    pub euid: u32,
    pub gid: u32,
    pub egid: u32,
}

pub trait ProcInfo: Send {
    fn uptime_ticks(&self) -> u64;
    fn free_frames(&self) -> usize;
    fn total_frames(&self) -> usize;
    fn current_pid(&self) -> u32;
    fn list_processes(&self) -> Vec<ProcEntry>;
}

const INO_ROOT: NodeId = 1;
const INO_UPTIME: NodeId = 2;
const INO_MEMINFO: NodeId = 3;
const INO_VERSION: NodeId = 4;
const INO_SELF: NodeId = 5;

fn pid_dir_ino(pid: u32) -> NodeId { 0x0001_0000 | pid }
fn pid_status_ino(pid: u32) -> NodeId { 0x0002_0000 | pid }
fn pid_cmdline_ino(pid: u32) -> NodeId { 0x0003_0000 | pid }

fn ino_kind(ino: NodeId) -> u32 { (ino >> 16) & 0xFF }
fn ino_pid(ino: NodeId) -> u32 { ino & 0xFFFF }

pub struct ProcFs {
    info: alloc::boxed::Box<dyn ProcInfo>,
}

impl ProcFs {
    pub fn new(info: alloc::boxed::Box<dyn ProcInfo>) -> Self {
        Self { info }
    }

    fn write_uptime(ticks: u64, out: &mut Vec<u8>) {
        let secs = ticks / 100;
        let cs = ticks % 100;
        fmt_u64(secs, out);
        out.push(b'.');
        if cs < 10 { out.push(b'0'); }
        fmt_u64(cs, out);
        out.push(b' ');
        fmt_u64(secs, out);
        out.push(b'.');
        if cs < 10 { out.push(b'0'); }
        fmt_u64(cs, out);
        out.push(b'\n');
    }

    fn write_meminfo(free: usize, total: usize, out: &mut Vec<u8>) {
        let total_kb = (total * 4) as u64;
        let free_kb = (free * 4) as u64;
        write_kv(b"MemTotal", total_kb, out);
        write_kv(b"MemFree", free_kb, out);
        write_kv(b"MemAvailable", free_kb, out);
        write_kv(b"Buffers", 0, out);
        write_kv(b"Cached", 0, out);
    }

    fn write_status(entry: &ProcEntry, out: &mut Vec<u8>) {
        out.extend_from_slice(b"Name:\t");
        let name_end = entry.name.iter().position(|&b| b == 0).unwrap_or(16);
        out.extend_from_slice(&entry.name[..name_end]);
        out.push(b'\n');
        out.extend_from_slice(b"State:\t");
        out.push(entry.state_char);
        out.push(b'\n');
        out.extend_from_slice(b"Tgid:\t");
        fmt_u64(entry.tgid as u64, out);
        out.push(b'\n');
        out.extend_from_slice(b"Pid:\t");
        fmt_u64(entry.pid as u64, out);
        out.push(b'\n');
        out.extend_from_slice(b"PPid:\t");
        fmt_u64(entry.ppid as u64, out);
        out.push(b'\n');
        out.extend_from_slice(b"Pgid:\t");
        fmt_u64(entry.pgid as u64, out);
        out.push(b'\n');
        out.extend_from_slice(b"Sid:\t");
        fmt_u64(entry.sid as u64, out);
        out.push(b'\n');
        out.extend_from_slice(b"Uid:\t");
        fmt_u64(entry.uid as u64, out);
        out.push(b'\t');
        fmt_u64(entry.euid as u64, out);
        out.push(b'\n');
        out.extend_from_slice(b"Gid:\t");
        fmt_u64(entry.gid as u64, out);
        out.push(b'\t');
        fmt_u64(entry.egid as u64, out);
        out.push(b'\n');
        if entry.vm_size_kb > 0 {
            out.extend_from_slice(b"VmSize:\t");
            fmt_u64(entry.vm_size_kb, out);
            out.extend_from_slice(b" kB\n");
        }
    }

    fn read_virtual(&mut self, ino: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
        let mut content: Vec<u8> = Vec::new();
        match ino {
            INO_UPTIME => Self::write_uptime(self.info.uptime_ticks(), &mut content),
            INO_MEMINFO => {
                let free = self.info.free_frames();
                let total = self.info.total_frames();
                Self::write_meminfo(free, total, &mut content);
            }
            INO_VERSION => content.extend_from_slice(b"Rinux version 0.1.0 (rustc no_std x86_64)\n"),
            INO_SELF => {
                fmt_u64(self.info.current_pid() as u64, &mut content);
                content.push(b'\n');
            }
            _ if ino_kind(ino) == 2 => {
                let pid = ino_pid(ino);
                let procs = self.info.list_processes();
                match procs.iter().find(|e| e.pid == pid) {
                    Some(entry) => Self::write_status(entry, &mut content),
                    None => return Err(VfsError::NotFound),
                }
            }
            _ if ino_kind(ino) == 3 => {
                let pid = ino_pid(ino);
                let procs = self.info.list_processes();
                match procs.iter().find(|e| e.pid == pid) {
                    Some(entry) => {
                        let name_end = entry.name.iter().position(|&b| b == 0).unwrap_or(16);
                        content.extend_from_slice(&entry.name[..name_end]);
                        content.push(0);
                    }
                    None => return Err(VfsError::NotFound),
                }
            }
            _ => return Err(VfsError::NotFound),
        }
        let start = offset as usize;
        if start >= content.len() { return Ok(0); }
        let count = buffer.len().min(content.len() - start);
        buffer[..count].copy_from_slice(&content[start..start + count]);
        Ok(count)
    }
}

fn fmt_u64(mut n: u64, out: &mut Vec<u8>) {
    if n == 0 { out.push(b'0'); return; }
    let mut tmp = [0u8; 20];
    let mut i = 20;
    while n > 0 {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    out.extend_from_slice(&tmp[i..]);
}

fn write_kv(key: &[u8], val: u64, out: &mut Vec<u8>) {
    out.extend_from_slice(key);
    out.extend_from_slice(b":\t");
    fmt_u64(val, out);
    out.extend_from_slice(b" kB\n");
}

impl FileSystem for ProcFs {
    fn open(&mut self, path: &str) -> Result<NodeId, VfsError> {
        if path == "/" { return Ok(INO_ROOT); }
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
        match segs.as_slice() {
            ["uptime"] => Ok(INO_UPTIME),
            ["meminfo"] => Ok(INO_MEMINFO),
            ["version"] => Ok(INO_VERSION),
            ["self"] => Ok(INO_SELF),
            [pid_str] => {
                let pid: u32 = parse_u32(pid_str).ok_or(VfsError::NotFound)?;
                let procs = self.info.list_processes();
                if procs.iter().any(|e| e.pid == pid) { Ok(pid_dir_ino(pid)) } else { Err(VfsError::NotFound) }
            }
            ["self", "status"] => {
                let pid = self.info.current_pid();
                Ok(pid_status_ino(pid))
            }
            ["self", "cmdline"] => {
                let pid = self.info.current_pid();
                Ok(pid_cmdline_ino(pid))
            }
            [pid_str, "status"] => {
                let pid: u32 = parse_u32(pid_str).ok_or(VfsError::NotFound)?;
                let procs = self.info.list_processes();
                if procs.iter().any(|e| e.pid == pid) { Ok(pid_status_ino(pid)) } else { Err(VfsError::NotFound) }
            }
            [pid_str, "cmdline"] => {
                let pid: u32 = parse_u32(pid_str).ok_or(VfsError::NotFound)?;
                let procs = self.info.list_processes();
                if procs.iter().any(|e| e.pid == pid) { Ok(pid_cmdline_ino(pid)) } else { Err(VfsError::NotFound) }
            }
            _ => Err(VfsError::NotFound),
        }
    }

    fn stat(&mut self, node: NodeId) -> Result<Stat, VfsError> {
        match node {
            INO_ROOT => Ok(Stat { node, size: 0, mode: 0o555, kind: FileType::Directory, uid: 0, gid: 0 }),
            INO_UPTIME | INO_MEMINFO | INO_VERSION | INO_SELF => {
                Ok(Stat { node, size: 65536, mode: 0o444, kind: FileType::Regular, uid: 0, gid: 0 })
            }
            _ => {
                match ino_kind(node) {
                    1 => Ok(Stat { node, size: 0, mode: 0o555, kind: FileType::Directory, uid: 0, gid: 0 }),
                    2 | 3 => Ok(Stat { node, size: 65536, mode: 0o444, kind: FileType::Regular, uid: 0, gid: 0 }),
                    _ => Err(VfsError::NotFound),
                }
            }
        }
    }

    fn read(&mut self, node: NodeId, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
        match node {
            INO_UPTIME | INO_MEMINFO | INO_VERSION | INO_SELF => {
                self.read_virtual(node, offset, buffer)
            }
            _ if matches!(ino_kind(node), 2 | 3) => self.read_virtual(node, offset, buffer),
            INO_ROOT => Err(VfsError::NotFile),
            _ if ino_kind(node) == 1 => Err(VfsError::NotFile),
            _ => Err(VfsError::NotFound),
        }
    }

    fn write(&mut self, _node: NodeId, _offset: u64, _buffer: &[u8]) -> Result<usize, VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn truncate(&mut self, _node: NodeId, _size: u64) -> Result<(), VfsError> {
        Err(VfsError::ReadOnly)
    }

    fn readdir(&mut self, node: NodeId, cursor: &mut DirCursor) -> Result<Option<DirEntry>, VfsError> {
        match node {
            INO_ROOT => self.readdir_root(cursor),
            _ if ino_kind(node) == 1 => self.readdir_pid(ino_pid(node), cursor),
            _ => Err(VfsError::NotDirectory),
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

impl ProcFs {
    fn readdir_root(&mut self, cursor: &mut DirCursor) -> Result<Option<DirEntry>, VfsError> {
        static STATIC_ENTRIES: &[(&str, NodeId, FileType)] = &[
            ("uptime", INO_UPTIME, FileType::Regular),
            ("meminfo", INO_MEMINFO, FileType::Regular),
            ("version", INO_VERSION, FileType::Regular),
            ("self", INO_SELF, FileType::Regular),
        ];
        match cursor.offset {
            0 => { cursor.offset = 1; Ok(Some(DirEntry { node: INO_ROOT, name: String::from("."), kind: FileType::Directory })) }
            1 => { cursor.offset = 2; Ok(Some(DirEntry { node: INO_ROOT, name: String::from(".."), kind: FileType::Directory })) }
            n if (n as usize) < 2 + STATIC_ENTRIES.len() => {
                let idx = (n as usize) - 2;
                let (name, ino, kind) = STATIC_ENTRIES[idx];
                cursor.offset += 1;
                Ok(Some(DirEntry { node: ino, name: String::from(name), kind }))
            }
            n => {
                let proc_idx = (n as usize) - 2 - STATIC_ENTRIES.len();
                let mut procs = self.info.list_processes();
                procs.retain(|entry| entry.pid == entry.tgid);
                if proc_idx >= procs.len() { return Ok(None); }
                let pid = procs[proc_idx].pid;
                cursor.offset += 1;
                let mut name = String::new();
                let mut tmp = [0u8; 20];
                let mut digits = 0;
                let mut n = pid;
                if n == 0 { tmp[0] = b'0'; digits = 1; } else {
                    while n > 0 { tmp[digits] = b'0' + (n % 10) as u8; n /= 10; digits += 1; }
                    tmp[..digits].reverse();
                }
                for &b in &tmp[..digits] { name.push(b as char); }
                Ok(Some(DirEntry { node: pid_dir_ino(pid), name, kind: FileType::Directory }))
            }
        }
    }

    fn readdir_pid(&mut self, pid: u32, cursor: &mut DirCursor) -> Result<Option<DirEntry>, VfsError> {
        let procs = self.info.list_processes();
        if !procs.iter().any(|e| e.pid == pid) { return Err(VfsError::NotFound); }
        let dir_ino = pid_dir_ino(pid);
        match cursor.offset {
            0 => { cursor.offset = 1; Ok(Some(DirEntry { node: dir_ino, name: String::from("."), kind: FileType::Directory })) }
            1 => { cursor.offset = 2; Ok(Some(DirEntry { node: INO_ROOT, name: String::from(".."), kind: FileType::Directory })) }
            2 => { cursor.offset = 3; Ok(Some(DirEntry { node: pid_status_ino(pid), name: String::from("status"), kind: FileType::Regular })) }
            3 => { cursor.offset = 4; Ok(Some(DirEntry { node: pid_cmdline_ino(pid), name: String::from("cmdline"), kind: FileType::Regular })) }
            _ => Ok(None),
        }
    }
}

fn parse_u32(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 10 { return None; }
    s.bytes().try_fold(0u32, |acc, b| {
        if b < b'0' || b > b'9' { None } else { acc.checked_mul(10)?.checked_add((b - b'0') as u32) }
    })
}
