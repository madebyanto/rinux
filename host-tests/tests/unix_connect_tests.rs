use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hosttest::cred::Credentials;
use hosttest::fs::ext2::Ext2;
use hosttest::fs::pipe::{set_hooks, PipeDirection};
use hosttest::fs::poll::{POLLIN, POLLOUT};
use hosttest::fs::ramdisk::RamDisk;
use hosttest::fs::tmpfs::TmpFs;
use hosttest::fs::vfs::{
    DirCursor, FileType, Vfs, VfsError, O_CREAT, O_EXCL, O_RDONLY, O_RDWR, O_TRUNC,
};
use hosttest::net::unix::*;
use hosttest::syscall_abi::*;

type SharedVfs = Arc<Mutex<Vfs>>;

struct Pin(SharedVfs, u32);

impl Drop for Pin {
    fn drop(&mut self) {
        self.0.lock().unwrap().close(self.1).unwrap();
    }
}

fn table() -> &'static UnixBindTable {
    Box::leak(Box::new(UnixBindTable::new()))
}

fn id() -> usize {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed) as usize
}

fn stream() -> SocketRef {
    UnixSocket::new(id(), SocketType::Stream, false)
}

fn nonblocking_stream() -> SocketRef {
    UnixSocket::new(id(), SocketType::Stream, true)
}

fn dgram() -> SocketRef {
    UnixSocket::new(id(), SocketType::Datagram, false)
}

fn path(name: &str) -> UnixAddr {
    UnixAddr::Pathname(name.as_bytes().to_vec())
}

fn abstract_name(name: &str) -> UnixAddr {
    UnixAddr::Abstract(name.as_bytes().to_vec())
}

fn errno_of(error: VfsError) -> Errno {
    match error {
        VfsError::AlreadyExists => EADDRINUSE,
        VfsError::NotFound => ENOENT,
        VfsError::Access => EACCES,
        VfsError::NotSocket => ECONNREFUSED,
        other => panic!("unexpected vfs error {other:?}"),
    }
}

fn bind_vfs(
    socket: &SocketRef,
    table: &'static UnixBindTable,
    vfs: &SharedVfs,
    address: UnixAddr,
    cred: &Credentials,
) -> Result<(), Errno> {
    UnixSocket::bind(socket, table, address, |name| {
        let name = std::str::from_utf8(name).unwrap();
        let node = vfs
            .lock()
            .unwrap()
            .create_socket(name, 0o755, cred)
            .map_err(errno_of)?;
        Ok((node, Box::new(Pin(vfs.clone(), node)) as NodePin))
    })
}

fn bind_abstract(socket: &SocketRef, table: &'static UnixBindTable, name: &str) -> Result<(), Errno> {
    UnixSocket::bind(socket, table, abstract_name(name), |_| panic!("no filesystem access"))
}

fn find(
    table: &UnixBindTable,
    vfs: &SharedVfs,
    kind: SocketType,
    address: &UnixAddr,
    cred: &Credentials,
) -> Result<SocketRef, Errno> {
    resolve(table, kind, address, |name| {
        vfs.lock()
            .unwrap()
            .lookup_socket(std::str::from_utf8(name).unwrap(), cred)
            .map_err(errno_of)
    })
}

fn find_abstract(table: &UnixBindTable, kind: SocketType, name: &str) -> Result<SocketRef, Errno> {
    resolve(table, kind, &abstract_name(name), |_| panic!("no filesystem access"))
}

fn tmp_vfs() -> SharedVfs {
    Arc::new(Mutex::new(Vfs::new(Box::new(TmpFs::new_with_root_mode(0o1777)))))
}

fn image_path(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "rinux-unix-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn ext2_image() -> Vec<u8> {
    let image = image_path("image");
    let status = Command::new("mke2fs")
        .args(["-t", "ext2", "-b", "1024", "-I", "128", "-F"])
        .arg(&image)
        .arg("2048")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("mke2fs must be installed");
    assert!(status.success());
    let data = fs::read(&image).unwrap();
    fs::remove_file(&image).ok();
    data
}

fn e2fsck(data: &[u8]) {
    let image = image_path("fsck");
    fs::write(&image, data).unwrap();
    let output = Command::new("e2fsck")
        .args(["-f", "-n"])
        .arg(&image)
        .output()
        .expect("e2fsck must be installed");
    fs::remove_file(&image).ok();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn ext2_vfs() -> SharedVfs {
    let filesystem = Ext2::mount_rw_with_clock(RamDisk::new(ext2_image()), || 1_700_000_000).unwrap();
    Arc::new(Mutex::new(Vfs::new(Box::new(filesystem))))
}

fn listener(table: &'static UnixBindTable, name: &str, backlog: u32) -> SocketRef {
    let socket = stream();
    bind_abstract(&socket, table, name).unwrap();
    UnixSocket::listen(&socket, backlog).unwrap();
    socket
}

fn connect(client: &SocketRef, listener: &SocketRef) -> Result<(), BlockError<()>> {
    UnixSocket::connect_stream(
        client,
        || Ok(listener.clone()),
        || Ok(stream()),
        |_, _| Err(()),
    )
}

fn accept(listener: &SocketRef) -> SocketRef {
    UnixSocket::try_accept(listener).unwrap().expect("pending connection")
}

fn read(socket: &SocketRef) -> RecvOutcome {
    let mut buffer = [0u8; 64];
    UnixSocket::recv(socket, &mut buffer, 0)
}

fn read_bytes(socket: &SocketRef) -> Vec<u8> {
    let mut buffer = [0u8; 64];
    match UnixSocket::recv(socket, &mut buffer, 0) {
        RecvOutcome::Data(count) => buffer[..count].to_vec(),
        other => panic!("expected data, got {other:?}"),
    }
}

fn user(uid: u32) -> Credentials {
    let mut cred = Credentials::root();
    cred.setgid(uid).unwrap();
    cred.setuid(uid).unwrap();
    cred
}

fn raw(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![1, 0];
    out.extend_from_slice(bytes);
    out
}

#[test]
fn addresses_parse_pathname_abstract_and_unnamed() {
    assert_eq!(parse_sockaddr_un(&raw(b"")), Ok(UnixAddr::Unnamed));
    assert_eq!(parse_sockaddr_un(&raw(b"/tmp/s\0junk")), Ok(path("/tmp/s")));
    assert_eq!(parse_sockaddr_un(&raw(b"/tmp/s")), Ok(path("/tmp/s")));
    assert_eq!(
        parse_sockaddr_un(&raw(b"\0a\0b")),
        Ok(UnixAddr::Abstract(b"a\0b".to_vec()))
    );
    assert_eq!(parse_sockaddr_un(&raw(b"\0")), Ok(UnixAddr::Abstract(Vec::new())));
    let full = raw(&[b'x'; SUN_PATH_MAX]);
    assert_eq!(full.len(), SOCKADDR_UN_MAX);
    assert_eq!(
        parse_sockaddr_un(&full),
        Ok(UnixAddr::Pathname(vec![b'x'; SUN_PATH_MAX]))
    );
}

#[test]
fn addresses_reject_bad_lengths_and_families() {
    assert_eq!(parse_sockaddr_un(&[]), Err(EINVAL));
    assert_eq!(parse_sockaddr_un(&[1]), Err(EINVAL));
    assert_eq!(parse_sockaddr_un(&[2, 0, b'a']), Err(EINVAL));
    assert_eq!(parse_sockaddr_un(&[0, 0]), Err(EINVAL));
    assert_eq!(parse_sockaddr_un(&raw(&[b'x'; SUN_PATH_MAX + 1])), Err(EINVAL));
    assert_eq!(sockaddr_family(&[0, 0, 7]), Some(AF_UNSPEC));
    assert_eq!(sockaddr_family(&[1]), None);
}

#[test]
fn addresses_serialize_with_linux_lengths() {
    assert_eq!(serialize_sockaddr_un(&UnixAddr::Unnamed), (vec![1, 0], 2));
    assert_eq!(serialize_sockaddr_un(&path("/s")), (raw(b"/s\0"), 5));
    assert_eq!(serialize_sockaddr_un(&abstract_name("ab")), (raw(b"\0ab"), 5));
    let long = UnixAddr::Pathname(vec![b'y'; SUN_PATH_MAX]);
    assert_eq!(serialize_sockaddr_un(&long).1 as usize, SOCKADDR_UN_MAX);
    for address in [UnixAddr::Unnamed, path("/s"), abstract_name("x\0y"), long] {
        let (bytes, length) = serialize_sockaddr_un(&address);
        assert_eq!(bytes.len(), length as usize);
        assert_eq!(parse_sockaddr_un(&bytes), Ok(address));
    }
}

fn pathname_bind_lifecycle(vfs: &SharedVfs, prefix: &str) {
    let table = table();
    let root = Credentials::root();
    let name = format!("{prefix}/sock");
    let first = stream();
    bind_vfs(&first, table, vfs, path(&name), &root).unwrap();
    let stat = vfs.lock().unwrap().stat(&name, &root).unwrap();
    assert_eq!(stat.kind, FileType::Socket);
    assert_eq!(stat.mode as u32 & S_IFMT, S_IFSOCK);
    assert_eq!(stat.mode & 0o7777, 0o755);
    assert_eq!(UnixSocket::local_name(&first).as_deref(), Some(&path(&name)));
    assert_eq!(bind_vfs(&first, table, vfs, path("/other"), &root), Err(EINVAL));
    assert_eq!(
        bind_vfs(&stream(), table, vfs, path(&name), &root),
        Err(EADDRINUSE)
    );
    drop(first);
    assert_eq!(table.len(), 0);
    assert_eq!(vfs.lock().unwrap().open_count(stat.node), 0);
    assert_eq!(
        bind_vfs(&stream(), table, vfs, path(&name), &root),
        Err(EADDRINUSE)
    );
    assert_eq!(
        find(table, vfs, SocketType::Stream, &path(&name), &root).err(),
        Some(ECONNREFUSED)
    );
    vfs.lock().unwrap().unlink(&name, &root).unwrap();
    assert_eq!(
        find(table, vfs, SocketType::Stream, &path(&name), &root).err(),
        Some(ENOENT)
    );
    let second = stream();
    bind_vfs(&second, table, vfs, path(&name), &root).unwrap();
}

#[test]
fn pathname_bind_on_tmpfs() {
    pathname_bind_lifecycle(&tmp_vfs(), "");
}

#[test]
fn pathname_bind_on_ext2() {
    pathname_bind_lifecycle(&ext2_vfs(), "");
}

#[test]
fn unnamed_bind_is_rejected_and_a_failed_create_can_be_retried() {
    let vfs = tmp_vfs();
    let table = table();
    let root = Credentials::root();
    let socket = stream();
    assert_eq!(
        bind_vfs(&socket, table, &vfs, UnixAddr::Unnamed, &root),
        Err(EINVAL)
    );
    assert_eq!(
        bind_vfs(&socket, table, &vfs, path("/missing/s"), &root),
        Err(ENOENT)
    );
    assert_eq!(
        bind_vfs(&socket, table, &vfs, path("/s/"), &root),
        Err(ENOENT)
    );
    bind_vfs(&socket, table, &vfs, path("/s"), &root).unwrap();
}

#[test]
fn socket_nodes_survive_rename_and_unlink_on_ext2() {
    let root = Credentials::root();
    let mut filesystem =
        Ext2::mount_rw_with_clock(RamDisk::new(ext2_image()), || 1_700_000_000).unwrap();
    filesystem.mkdir("/d", 0o755, (0, 0)).unwrap();
    let node = filesystem.create_socket("/s", 0o700, (0, 0)).unwrap();
    filesystem.create_socket("/t", 0o700, (0, 0)).unwrap();
    filesystem.rename("/s", "/t", false).unwrap();
    filesystem.rename("/t", "/d/u", false).unwrap();
    filesystem.create_link("/d/u", "/hard").unwrap();
    assert_eq!(filesystem.lookup("/d/u").unwrap(), node);
    let mut vfs = Vfs::new(Box::new(filesystem));
    let directory = vfs.stat("/d", &root).unwrap().node;
    let mut cursor = DirCursor::new();
    let mut seen = false;
    while let Some(entry) = vfs.readdir(directory, &mut cursor).unwrap() {
        if entry.name == "u" {
            assert_eq!(entry.kind, FileType::Socket);
            seen = true;
        }
    }
    assert!(seen);
}

#[test]
fn ext2_stays_consistent_around_socket_nodes() {
    let mut filesystem =
        Ext2::mount_rw_with_clock(RamDisk::new(ext2_image()), || 1_700_000_000).unwrap();
    filesystem.mkdir("/d", 0o755, (0, 0)).unwrap();
    filesystem.create_socket("/s", 0o755, (0, 0)).unwrap();
    filesystem.create_socket("/d/kept", 0o755, (0, 0)).unwrap();
    filesystem.create_socket("/victim", 0o755, (0, 0)).unwrap();
    filesystem.rename("/s", "/d/moved", false).unwrap();
    filesystem.rename("/d/moved", "/victim", false).unwrap();
    let node = filesystem.unlink("/victim", true).unwrap();
    filesystem.release_unlinked_inode(node).unwrap();
    filesystem.sync().unwrap();
    e2fsck(filesystem.device().data());
}

#[test]
fn a_bound_inode_is_not_reused_while_the_socket_lives() {
    let vfs = ext2_vfs();
    let table = table();
    let root = Credentials::root();
    let old = stream();
    bind_vfs(&old, table, &vfs, path("/s"), &root).unwrap();
    let old_node = vfs.lock().unwrap().stat("/s", &root).unwrap().node;
    vfs.lock().unwrap().unlink("/s", &root).unwrap();
    let new = stream();
    bind_vfs(&new, table, &vfs, path("/s"), &root).unwrap();
    let new_node = vfs.lock().unwrap().stat("/s", &root).unwrap().node;
    assert_ne!(old_node, new_node);
    let found = find(table, &vfs, SocketType::Stream, &path("/s"), &root).unwrap();
    assert!(Arc::ptr_eq(&found, &new));
    drop(found);
    drop(old);
    assert_eq!(vfs.lock().unwrap().open_count(old_node), 0);
    assert_eq!(vfs.lock().unwrap().open_count(new_node), 1);
}

#[test]
fn open_refuses_socket_nodes() {
    let vfs = tmp_vfs();
    let root = Credentials::root();
    bind_vfs(&stream(), table(), &vfs, path("/s"), &root).unwrap();
    let mut vfs = vfs.lock().unwrap();
    assert_eq!(vfs.open("/s", &root).err(), Some(VfsError::NoSuchDevice));
    for flags in [O_RDONLY, O_RDWR, O_RDWR | O_TRUNC, O_RDWR | O_CREAT] {
        assert_eq!(
            vfs.open_with_flags("/s", flags, 0o644, &root).err(),
            Some(VfsError::NoSuchDevice)
        );
    }
    assert_eq!(
        vfs.open_with_flags("/s", O_CREAT | O_EXCL, 0o644, &root).err(),
        Some(VfsError::AlreadyExists)
    );
}

#[test]
fn abstract_names_live_outside_the_filesystem_and_vanish_on_drop() {
    let table = table();
    let first = stream();
    bind_abstract(&first, table, "name").unwrap();
    assert_eq!(bind_abstract(&stream(), table, "name"), Err(EADDRINUSE));
    assert_eq!(bind_abstract(&first, table, "other"), Err(EINVAL));
    let datagram = dgram();
    bind_abstract(&datagram, table, "name").unwrap();
    assert_eq!(table.len(), 2);
    drop(first);
    assert_eq!(table.len(), 1);
    assert_eq!(
        find_abstract(table, SocketType::Stream, "name").err(),
        Some(ECONNREFUSED)
    );
    bind_abstract(&stream(), table, "name").unwrap();
    assert_eq!(table.len(), 1);
}

#[test]
fn listen_requires_a_bound_unconnected_stream() {
    let table = table();
    assert_eq!(UnixSocket::listen(&stream(), 1), Err(EINVAL));
    let datagram = dgram();
    bind_abstract(&datagram, table, "d").unwrap();
    assert_eq!(UnixSocket::listen(&datagram, 1), Err(EOPNOTSUPP));
    let (first, _second) = UnixSocket::pair(SocketType::Stream, id(), id(), false);
    bind_abstract(&first, table, "p").unwrap();
    assert_eq!(UnixSocket::listen(&first, 1), Err(EINVAL));
    let server = listener(table, "l", 1);
    assert_eq!(UnixSocket::listen(&server, 4), Ok(()));
    assert_eq!(UnixSocket::state(&server), ConnState::Listening);
}

#[test]
fn accept_requires_a_listening_stream() {
    assert_eq!(UnixSocket::try_accept(&stream()).err(), Some(EINVAL));
    assert_eq!(UnixSocket::try_accept(&dgram()).err(), Some(EOPNOTSUPP));
    let server = listener(table(), "a", 2);
    assert!(UnixSocket::try_accept(&server).unwrap().is_none());
    assert!(!UnixSocket::acceptable(&server));
}

#[test]
fn connect_accept_and_exchange_data_both_ways() {
    let vfs = tmp_vfs();
    let table = table();
    let root = Credentials::root();
    let server = stream();
    bind_vfs(&server, table, &vfs, path("/srv"), &root).unwrap();
    UnixSocket::listen(&server, 4).unwrap();
    assert_eq!(UnixSocket::poll_events(&server, POLLIN | POLLOUT), 0);
    let client = stream();
    let found = find(table, &vfs, SocketType::Stream, &path("/srv"), &root).unwrap();
    connect(&client, &found).unwrap();
    assert_ne!(UnixSocket::poll_events(&server, POLLIN) & POLLIN, 0);
    assert_eq!(UnixSocket::send(&client, b"early", 0), SendOutcome::Sent(5));
    let accepted = accept(&server);
    assert_eq!(UnixSocket::poll_events(&server, POLLIN), 0);
    assert_eq!(read_bytes(&accepted), b"early");
    assert_eq!(UnixSocket::send(&accepted, b"reply", 0), SendOutcome::Sent(5));
    assert_eq!(read_bytes(&client), b"reply");
    assert_eq!(
        UnixSocket::peer_name(&client).unwrap().as_deref(),
        Some(&path("/srv"))
    );
    assert_eq!(
        UnixSocket::local_name(&accepted).as_deref(),
        Some(&path("/srv"))
    );
    assert_eq!(UnixSocket::local_name(&client), None);
    assert_eq!(UnixSocket::peer_name(&accepted), Ok(None));
    assert_eq!(UnixSocket::peer_name(&server).err(), Some(ENOTCONN));
}

#[test]
fn a_bound_client_is_named_and_an_accepted_socket_does_not_unbind() {
    let table = table();
    let server = listener(table, "srv", 2);
    let client = stream();
    bind_abstract(&client, table, "cli").unwrap();
    connect(&client, &server).unwrap();
    let accepted = accept(&server);
    assert_eq!(
        UnixSocket::peer_name(&accepted).unwrap().as_deref(),
        Some(&abstract_name("cli"))
    );
    assert_eq!(bind_abstract(&accepted, table, "new"), Err(EINVAL));
    drop(accepted);
    assert!(find_abstract(table, SocketType::Stream, "srv").is_ok());
    drop(server);
    assert_eq!(
        UnixSocket::peer_name(&client).unwrap().as_deref(),
        Some(&abstract_name("srv"))
    );
}

#[test]
fn connect_reports_state_and_type_errors() {
    let table = table();
    let server = listener(table, "s", 4);
    let client = stream();
    connect(&client, &server).unwrap();
    assert_eq!(connect(&client, &server), Err(BlockError::Errno(EISCONN)));
    assert_eq!(connect(&server, &server), Err(BlockError::Errno(EINVAL)));
    let idle = stream();
    bind_abstract(&idle, table, "idle").unwrap();
    assert_eq!(connect(&stream(), &idle), Err(BlockError::Errno(ECONNREFUSED)));
    assert_eq!(connect(&stream(), &dgram()), Err(BlockError::Errno(EPROTOTYPE)));
}

#[test]
fn a_full_backlog_fails_without_blocking_and_waits_otherwise() {
    let table = table();
    let server = listener(table, "s", 1);
    connect(&stream(), &server).unwrap();
    assert!(!UnixSocket::connectable(&server));
    assert_eq!(
        connect(&nonblocking_stream(), &server),
        Err(BlockError::Errno(EAGAIN))
    );
    let client = stream();
    assert_eq!(connect(&client, &server), Err(BlockError::Wait(())));
    assert_eq!(UnixSocket::state(&client), ConnState::Unconnected);
    let mut accepted = Vec::new();
    let outcome: Result<(), BlockError<()>> = UnixSocket::connect_stream(
        &client,
        || find_abstract(table, SocketType::Stream, "s"),
        || Ok(stream()),
        |waited, _| {
            assert_eq!(waited, UnixSocket::id(&server));
            accepted.push(accept(&server));
            Ok(())
        },
    );
    assert_eq!(outcome, Ok(()));
    assert_eq!(UnixSocket::state(&client), ConnState::Connected);
}

#[test]
fn closing_the_listener_releases_a_waiting_connector() {
    let table = table();
    let server = listener(table, "s", 1);
    let queued = stream();
    connect(&queued, &server).unwrap();
    let client = stream();
    let mut held = Some(server);
    let outcome: Result<(), BlockError<()>> = UnixSocket::connect_stream(
        &client,
        || find_abstract(table, SocketType::Stream, "s"),
        || Ok(stream()),
        |_, weak| {
            held.take();
            assert!(weak.upgrade().is_none());
            Ok(())
        },
    );
    assert_eq!(outcome, Err(BlockError::Errno(ECONNREFUSED)));
    assert_eq!(read(&queued), RecvOutcome::Eof);
    assert_eq!(UnixSocket::send(&queued, b"x", 0), SendOutcome::BrokenPipe);
}

#[test]
fn a_client_closed_before_accept_leaves_eof_behind() {
    let server = listener(table(), "s", 1);
    let client = stream();
    connect(&client, &server).unwrap();
    UnixSocket::send(&client, b"bye", 0);
    drop(client);
    let accepted = accept(&server);
    assert_eq!(read_bytes(&accepted), b"bye");
    assert_eq!(read(&accepted), RecvOutcome::Eof);
}

#[test]
fn requeue_puts_the_connection_back_at_the_front() {
    let server = listener(table(), "s", 4);
    let (first, second) = (stream(), stream());
    connect(&first, &server).unwrap();
    connect(&second, &server).unwrap();
    let taken = accept(&server);
    let taken_id = UnixSocket::id(&taken);
    UnixSocket::requeue(&server, taken);
    assert_eq!(UnixSocket::id(&accept(&server)), taken_id);
}

#[test]
fn connecting_needs_write_permission_on_the_socket_node() {
    let vfs = tmp_vfs();
    let table = table();
    let root = Credentials::root();
    let owner = user(100);
    let other = user(200);
    let server = stream();
    bind_vfs(&server, table, &vfs, path("/s"), &owner).unwrap();
    let kind = SocketType::Stream;
    assert!(find(table, &vfs, kind, &path("/s"), &owner).is_ok());
    assert!(find(table, &vfs, kind, &path("/s"), &root).is_ok());
    assert_eq!(
        find(table, &vfs, kind, &path("/s"), &other).err(),
        Some(EACCES)
    );
    vfs.lock().unwrap().chmod("/s", 0o777, &owner).unwrap();
    assert!(find(table, &vfs, kind, &path("/s"), &other).is_ok());
    vfs.lock()
        .unwrap()
        .open_with_flags("/plain", O_CREAT, 0o666, &root)
        .unwrap();
    assert_eq!(
        find(table, &vfs, kind, &path("/plain"), &root).err(),
        Some(ECONNREFUSED)
    );
}

#[test]
fn binding_needs_write_permission_on_the_parent() {
    let vfs = tmp_vfs();
    let root = Credentials::root();
    vfs.lock().unwrap().mkdir("/closed", 0o755, &root).unwrap();
    assert_eq!(
        bind_vfs(&stream(), table(), &vfs, path("/closed/s"), &user(100)),
        Err(EACCES)
    );
}

#[test]
fn unconnected_datagrams_carry_the_bound_sender_address() {
    let table = table();
    let receiver = dgram();
    bind_abstract(&receiver, table, "rx").unwrap();
    let bound = dgram();
    bind_abstract(&bound, table, "tx").unwrap();
    let anonymous = dgram();
    assert_eq!(UnixSocket::poll_events(&receiver, POLLIN), 0);
    assert_eq!(
        UnixSocket::send_to(&bound, &receiver, b"one", 0),
        SendOutcome::Sent(3)
    );
    assert_eq!(
        UnixSocket::send_to(&anonymous, &receiver, b"two", 0),
        SendOutcome::Sent(3)
    );
    assert_ne!(UnixSocket::poll_events(&receiver, POLLIN) & POLLIN, 0);
    let mut buffer = [0u8; 8];
    let (outcome, source) = UnixSocket::recv_from(&receiver, &mut buffer, MSG_PEEK);
    assert_eq!(outcome, RecvOutcome::Data(3));
    assert_eq!(source.as_deref(), Some(&abstract_name("tx")));
    let (_, source) = UnixSocket::recv_from(&receiver, &mut buffer, 0);
    assert_eq!(source.as_deref(), Some(&abstract_name("tx")));
    let (outcome, source) = UnixSocket::recv_from(&receiver, &mut buffer, 0);
    assert_eq!((outcome, source), (RecvOutcome::Data(3), None));
    assert_eq!(&buffer[..3], b"two");
    assert_eq!(
        UnixSocket::send_to(&bound, &stream(), b"x", 0),
        SendOutcome::WrongType
    );
}

#[test]
fn connected_datagrams_filter_senders_and_can_disconnect() {
    let table = table();
    let receiver = dgram();
    bind_abstract(&receiver, table, "rx").unwrap();
    let client = dgram();
    assert_eq!(UnixSocket::send(&client, b"x", 0), SendOutcome::NotConnected);
    UnixSocket::connect_datagram(&client, &receiver).unwrap();
    assert_eq!(
        UnixSocket::peer_name(&client).unwrap().as_deref(),
        Some(&abstract_name("rx"))
    );
    assert_eq!(UnixSocket::send(&client, b"hi", 0), SendOutcome::Sent(2));
    assert_eq!(read_bytes(&receiver), b"hi");
    let other = dgram();
    bind_abstract(&other, table, "other").unwrap();
    UnixSocket::connect_datagram(&receiver, &other).unwrap();
    assert_eq!(UnixSocket::send(&client, b"no", 0), SendOutcome::NotPermitted);
    assert_eq!(
        UnixSocket::send_to(&dgram(), &receiver, b"no", 0),
        SendOutcome::NotPermitted
    );
    assert_eq!(
        UnixSocket::connect_datagram(&dgram(), &receiver),
        Err(EPERM)
    );
    UnixSocket::disconnect_datagram(&receiver);
    assert_eq!(UnixSocket::state(&receiver), ConnState::Unconnected);
    assert_eq!(UnixSocket::send(&client, b"ok", 0), SendOutcome::Sent(2));
    UnixSocket::connect_datagram(&client, &other).unwrap();
    assert_eq!(UnixSocket::send(&client, b"go", 0), SendOutcome::Sent(2));
    assert_eq!(read_bytes(&other), b"go");
    assert_eq!(
        UnixSocket::connect_datagram(&client, &stream()),
        Err(EPROTOTYPE)
    );
}

#[test]
fn a_vanished_datagram_target_refuses_and_disconnects() {
    let receiver = dgram();
    let client = dgram();
    UnixSocket::connect_datagram(&client, &receiver).unwrap();
    drop(receiver);
    assert_eq!(UnixSocket::send(&client, b"x", 0), SendOutcome::Refused);
    assert_eq!(UnixSocket::send(&client, b"x", 0), SendOutcome::NotConnected);
    assert_eq!(read(&client), RecvOutcome::WouldBlock);
}

#[test]
fn closing_a_connected_datagram_client_does_not_end_the_target() {
    let receiver = dgram();
    let client = dgram();
    UnixSocket::connect_datagram(&client, &receiver).unwrap();
    drop(client);
    assert_eq!(read(&receiver), RecvOutcome::WouldBlock);
}

#[test]
fn a_reconnected_pair_member_is_not_ended_by_its_old_partner() {
    let (first, second) = UnixSocket::pair(SocketType::Datagram, id(), id(), false);
    let other = dgram();
    UnixSocket::connect_datagram(&first, &other).unwrap();
    drop(second);
    assert_eq!(read(&first), RecvOutcome::WouldBlock);
    assert_eq!(UnixSocket::send(&first, b"x", 0), SendOutcome::Sent(1));
}

fn fill(receiver: &SocketRef) {
    let sender = dgram();
    for _ in 0..DGRAM_MAX_PACKETS {
        assert_eq!(
            UnixSocket::send_to(&sender, receiver, b"x", 0),
            SendOutcome::Sent(1)
        );
    }
}

#[test]
fn blocked_datagram_senders_wait_on_the_target() {
    let table = table();
    let receiver = dgram();
    bind_abstract(&receiver, table, "rx").unwrap();
    fill(&receiver);
    let sender = dgram();
    let resolve_rx = || find_abstract(table, SocketType::Datagram, "rx");
    assert_eq!(
        UnixSocket::send_datagram_to(&sender, b"y", MSG_DONTWAIT, resolve_rx, |_, _| Err(())),
        Ok(SendOutcome::WouldBlock)
    );
    let outcome: Result<SendOutcome, BlockError<()>> =
        UnixSocket::send_datagram_to(&sender, b"y", 0, resolve_rx, |waited, weak| {
            assert_eq!(waited, UnixSocket::id(&receiver));
            assert!(!UnixSocket::has_space(&weak.upgrade().unwrap(), 1));
            read(&receiver);
            assert!(UnixSocket::has_space(&weak.upgrade().unwrap(), 1));
            Ok(())
        });
    assert_eq!(outcome, Ok(SendOutcome::Sent(1)));
    UnixSocket::connect_datagram(&sender, &receiver).unwrap();
    assert_eq!(UnixSocket::write_wait_id(&sender), UnixSocket::id(&receiver));
    assert!(!UnixSocket::writable(&sender, 1));
    assert_eq!(UnixSocket::poll_events(&sender, POLLOUT), 0);
    let mut held = Some(receiver);
    let outcome: Result<SendOutcome, BlockError<()>> = UnixSocket::send_datagram_to(
        &dgram(),
        b"z",
        0,
        || find_abstract(table, SocketType::Datagram, "rx"),
        |_, _| {
            held.take();
            Ok(())
        },
    );
    assert_eq!(outcome, Err(BlockError::Errno(ECONNREFUSED)));
}

fn receive(
    socket: &SocketRef,
    flags: u32,
    length: usize,
    mut wait: impl FnMut(usize) -> Result<(), ()>,
) -> Result<Vec<u8>, BlockError<()>> {
    let mut bounce = vec![0u8; length.min(3)];
    let mut out = vec![0u8; length];
    let received = UnixSocket::receive(
        socket,
        flags,
        length,
        &mut bounce,
        |offset, data| out[offset..offset + data.len()].copy_from_slice(data),
        |count| wait(count),
    )?;
    out.truncate(received.count);
    Ok(out)
}

#[test]
fn waitall_keeps_reading_until_the_buffer_is_full() {
    let (a, b) = UnixSocket::pair(SocketType::Stream, id(), id(), false);
    UnixSocket::send(&a, b"abcd", 0);
    let mut chunks = vec![&b"ef"[..], &b"ghij"[..]].into_iter();
    let data = receive(&b, MSG_WAITALL, 10, |_| {
        UnixSocket::send(&a, chunks.next().unwrap(), 0);
        Ok(())
    });
    assert_eq!(data, Ok(b"abcdefghij".to_vec()));
}

#[test]
fn waitall_returns_what_it_has_on_eof_or_interruption() {
    let (a, b) = UnixSocket::pair(SocketType::Stream, id(), id(), false);
    UnixSocket::send(&a, b"ab", 0);
    assert_eq!(
        receive(&b, MSG_WAITALL, 8, |count| {
            assert_eq!(count, 2);
            Err(())
        }),
        Ok(b"ab".to_vec())
    );
    assert_eq!(
        receive(&b, MSG_WAITALL, 8, |count| {
            assert_eq!(count, 0);
            Err(())
        }),
        Err(BlockError::Wait(()))
    );
    UnixSocket::send(&a, b"cd", 0);
    drop(a);
    assert_eq!(
        receive(&b, MSG_WAITALL, 8, |_| panic!("eof must not wait")),
        Ok(b"cd".to_vec())
    );
    assert_eq!(receive(&b, MSG_WAITALL, 8, |_| Ok(())), Ok(Vec::new()));
}

#[test]
fn waitall_is_ignored_without_blocking_with_peek_and_on_datagrams() {
    let (a, b) = UnixSocket::pair(SocketType::Stream, id(), id(), false);
    UnixSocket::send(&a, b"ab", 0);
    let never = |_| -> Result<(), ()> { panic!("must not wait") };
    assert_eq!(receive(&b, MSG_WAITALL | MSG_PEEK, 8, never), Ok(b"ab".to_vec()));
    assert_eq!(
        receive(&b, MSG_WAITALL | MSG_DONTWAIT, 8, never),
        Ok(b"ab".to_vec())
    );
    assert_eq!(
        receive(&b, MSG_WAITALL | MSG_DONTWAIT, 8, never),
        Err(BlockError::Errno(EAGAIN))
    );
    UnixSocket::set_nonblock(&b, true);
    UnixSocket::send(&a, b"cd", 0);
    assert_eq!(receive(&b, MSG_WAITALL, 8, never), Ok(b"cd".to_vec()));
    let (a, b) = UnixSocket::pair(SocketType::Datagram, id(), id(), false);
    UnixSocket::send(&a, b"ab", 0);
    UnixSocket::send(&a, b"cd", 0);
    assert_eq!(receive(&b, MSG_WAITALL, 3, never), Ok(b"ab".to_vec()));
    assert!(flags_supported(MSG_WAITALL));
    assert!(!wait_all(SocketType::Datagram, true, MSG_WAITALL));
    assert!(!wait_all(SocketType::Stream, false, MSG_WAITALL));
    assert!(wait_all(SocketType::Stream, true, MSG_WAITALL));
}

static EVENTS: Mutex<Vec<(usize, &'static str)>> = Mutex::new(Vec::new());

fn record_wake(socket: usize, direction: PipeDirection) {
    let side = match direction {
        PipeDirection::Read => "read",
        PipeDirection::Write => "write",
    };
    EVENTS.lock().unwrap().push((socket, side));
}

fn record_release(socket: usize) {
    EVENTS.lock().unwrap().push((socket, "release"));
}

fn events_of(socket: usize) -> Vec<&'static str> {
    let mut events = EVENTS.lock().unwrap();
    let found = events
        .iter()
        .filter(|(owner, _)| *owner == socket)
        .map(|(_, event)| *event)
        .collect();
    events.retain(|(owner, _)| *owner != socket);
    found
}

#[test]
fn connection_events_wake_the_right_queues() {
    set_hooks(record_wake, record_release);
    let table = table();
    let server = UnixSocket::new(90_001, SocketType::Stream, false);
    bind_abstract(&server, table, "s").unwrap();
    UnixSocket::listen(&server, 1).unwrap();
    events_of(90_001);
    let client = UnixSocket::new(90_002, SocketType::Stream, false);
    connect(&client, &server).unwrap();
    assert_eq!(events_of(90_001), ["read"]);
    accept(&server);
    assert_eq!(events_of(90_001), ["write"]);
    drop(server);
    assert_eq!(events_of(90_001), ["read", "write", "release"]);
    let receiver = UnixSocket::new(90_003, SocketType::Datagram, false);
    UnixSocket::send_to(&dgram(), &receiver, b"x", 0);
    assert_eq!(events_of(90_003), ["read"]);
    read(&receiver);
    assert_eq!(events_of(90_003), ["write"]);
    drop(receiver);
    assert_eq!(events_of(90_003), ["read", "write", "release"]);
}
