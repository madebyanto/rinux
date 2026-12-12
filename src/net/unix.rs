#![allow(dead_code)]

use crate::arch::x86_64::cpu;
use crate::fs::pipe::{notify_release, notify_wake, PipeDirection};
use crate::fs::vfs::NodeId;
use crate::fs::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT, POLLRDNORM, POLLWRNORM};
use crate::sync::SpinLock;
use crate::syscall::abi::{
    AF_UNIX, EADDRINUSE, EAFNOSUPPORT, EAGAIN, ECONNREFUSED, EINVAL, EISCONN, EMSGSIZE, ENOMEM,
    ENOTCONN, EOPNOTSUPP, EPERM, EPROTONOSUPPORT, EPROTOTYPE, ESOCKTNOSUPPORT, MSG_DONTWAIT,
    MSG_NOSIGNAL, MSG_PEEK, MSG_WAITALL, SHUT_RD, SHUT_RDWR, SHUT_WR, SOCK_CLOEXEC, SOCK_DGRAM,
    SOCK_NONBLOCK, SOCK_STREAM, SOCK_TYPE_MASK,
};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

pub const STREAM_CAPACITY: usize = 64 * 1024;
pub const DGRAM_MAX_BYTES: usize = 64 * 1024;
pub const DGRAM_MAX_PACKETS: usize = 64;
pub const MSG_KNOWN: u32 = MSG_PEEK | MSG_DONTWAIT | MSG_NOSIGNAL | MSG_WAITALL;
pub const SUN_PATH_MAX: usize = 108;
pub const SOCKADDR_UN_MAX: usize = 2 + SUN_PATH_MAX;
pub const BACKLOG_MAX: usize = 128;
pub const BIND_TABLE_CAPACITY: usize = 64;
const ACCEPT_QUEUE_SPARE: usize = 16;

pub type Errno = i64;
pub type SocketRef = Arc<SpinLock<UnixSocket>>;
pub type SocketWeak = Weak<SpinLock<UnixSocket>>;
pub type NodePin = Box<dyn Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnixAddr {
    Unnamed,
    Pathname(Vec<u8>),
    Abstract(Vec<u8>),
}

pub fn sockaddr_family(raw: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes([*raw.first()?, *raw.get(1)?]))
}

pub fn parse_sockaddr_un(raw: &[u8]) -> Result<UnixAddr, Errno> {
    if raw.len() > SOCKADDR_UN_MAX || sockaddr_family(raw) != Some(AF_UNIX as u16) {
        return Err(EINVAL);
    }
    let path = &raw[2..];
    Ok(match path.first() {
        None => UnixAddr::Unnamed,
        Some(0) => UnixAddr::Abstract(path[1..].to_vec()),
        Some(_) => {
            let end = path.iter().position(|byte| *byte == 0).unwrap_or(path.len());
            UnixAddr::Pathname(path[..end].to_vec())
        }
    })
}

pub fn serialize_sockaddr_un(addr: &UnixAddr) -> (Vec<u8>, u32) {
    let mut raw = Vec::with_capacity(SOCKADDR_UN_MAX);
    raw.extend_from_slice(&(AF_UNIX as u16).to_le_bytes());
    match addr {
        UnixAddr::Unnamed => {}
        UnixAddr::Pathname(path) => {
            raw.extend_from_slice(&path[..path.len().min(SUN_PATH_MAX)]);
            if raw.len() < SOCKADDR_UN_MAX {
                raw.push(0);
            }
        }
        UnixAddr::Abstract(name) => {
            raw.push(0);
            raw.extend_from_slice(&name[..name.len().min(SUN_PATH_MAX - 1)]);
        }
    }
    let length = raw.len() as u32;
    (raw, length)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketType {
    Stream,
    Datagram,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Unconnected,
    Listening,
    Connected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketError {
    BadFlags,
    BadFamily,
    BadType,
    BadProtocol,
    BadHow,
    NotConnected,
    MessageSize,
}

impl SocketError {
    pub const fn errno(self) -> i64 {
        match self {
            SocketError::BadFlags | SocketError::BadHow => EINVAL,
            SocketError::BadFamily => EAFNOSUPPORT,
            SocketError::BadType => ESOCKTNOSUPPORT,
            SocketError::BadProtocol => EPROTONOSUPPORT,
            SocketError::NotConnected => ENOTCONN,
            SocketError::MessageSize => EMSGSIZE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SocketSpec {
    pub kind: SocketType,
    pub nonblock: bool,
    pub cloexec: bool,
}

pub fn parse_socket_args(
    domain: u64,
    sock_type: u64,
    protocol: u64,
) -> Result<SocketSpec, SocketError> {
    let flags = SOCK_NONBLOCK | SOCK_CLOEXEC;
    if sock_type & !(flags | SOCK_TYPE_MASK) != 0 {
        return Err(SocketError::BadFlags);
    }
    if domain != AF_UNIX {
        return Err(SocketError::BadFamily);
    }
    let kind = match sock_type & SOCK_TYPE_MASK {
        SOCK_STREAM => SocketType::Stream,
        SOCK_DGRAM => SocketType::Datagram,
        0 | 6..=15 => return Err(SocketError::BadFlags),
        _ => return Err(SocketError::BadType),
    };
    if protocol != 0 {
        return Err(SocketError::BadProtocol);
    }
    Ok(SocketSpec {
        kind,
        nonblock: sock_type & SOCK_NONBLOCK != 0,
        cloexec: sock_type & SOCK_CLOEXEC != 0,
    })
}

pub const fn should_block(nonblock: bool, flags: u32) -> bool {
    !nonblock && flags & MSG_DONTWAIT == 0
}

pub const fn flags_supported(flags: u32) -> bool {
    flags & !MSG_KNOWN == 0
}

pub const fn raises_sigpipe(flags: u32) -> bool {
    flags & MSG_NOSIGNAL == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    Sent(usize),
    WouldBlock,
    BrokenPipe,
    NotConnected,
    TooBig,
    NoMemory,
    Refused,
    NotPermitted,
    WrongType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError<E> {
    Errno(Errno),
    Wait(E),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub count: usize,
    pub source: Option<Arc<UnixAddr>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvOutcome {
    Data(usize),
    Eof,
    WouldBlock,
    NotConnected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindKey {
    Node(NodeId),
    Abstract(SocketType, Arc<UnixAddr>),
}

struct BindEntry {
    key: BindKey,
    owner: usize,
    socket: SocketWeak,
}

pub struct UnixBindTable {
    entries: SpinLock<[Option<BindEntry>; BIND_TABLE_CAPACITY]>,
}

pub static BIND_TABLE: UnixBindTable = UnixBindTable::new();

impl UnixBindTable {
    pub const fn new() -> Self {
        Self {
            entries: SpinLock::new([const { None }; BIND_TABLE_CAPACITY]),
        }
    }

    fn insert(&self, key: BindKey, owner: usize, socket: SocketWeak) -> Result<(), Errno> {
        let stale = cpu::without_interrupts(|| {
            let mut entries = self.entries.lock();
            let mut slot = None;
            for (index, entry) in entries.iter().enumerate() {
                match entry {
                    Some(entry) if entry.key == key => {
                        if entry.socket.strong_count() > 0 {
                            return Err(EADDRINUSE);
                        }
                        slot = Some(index);
                        break;
                    }
                    None if slot.is_none() => slot = Some(index),
                    _ => {}
                }
            }
            let index = slot.ok_or(ENOMEM)?;
            Ok(entries[index].replace(BindEntry { key, owner, socket }))
        })?;
        drop(stale);
        Ok(())
    }

    pub fn lookup(&self, key: &BindKey) -> Option<SocketRef> {
        let weak = cpu::without_interrupts(|| {
            self.entries
                .lock()
                .iter()
                .flatten()
                .find(|entry| entry.key == *key)
                .map(|entry| entry.socket.clone())
        });
        weak.and_then(|weak| weak.upgrade())
    }

    fn remove(&self, owner: usize) {
        let removed = cpu::without_interrupts(|| {
            self.entries
                .lock()
                .iter_mut()
                .find(|slot| slot.as_ref().map_or(false, |entry| entry.owner == owner))
                .and_then(Option::take)
        });
        drop(removed);
    }

    pub fn len(&self) -> usize {
        cpu::without_interrupts(|| self.entries.lock().iter().flatten().count())
    }
}

struct Binding {
    table: &'static UnixBindTable,
    pin: Option<NodePin>,
}

struct Packet {
    data: Vec<u8>,
    source: Option<Arc<UnixAddr>>,
}

pub struct UnixSocket {
    id: usize,
    peer_id: Option<usize>,
    kind: SocketType,
    state: ConnState,
    ring: Vec<u8>,
    start: usize,
    len: usize,
    packets: VecDeque<Packet>,
    packet_bytes: usize,
    shut_rd: bool,
    shut_wr: bool,
    peer_shut_rd: bool,
    peer_shut_wr: bool,
    peer_closed: bool,
    nonblock: bool,
    peer: Option<SocketWeak>,
    paired: bool,
    local: Option<Arc<UnixAddr>>,
    peer_addr: Option<Arc<UnixAddr>>,
    binding: Option<Binding>,
    bind_pending: bool,
    backlog: usize,
    pending: VecDeque<SocketRef>,
}

fn locked<T>(socket: &SocketRef, operation: impl FnOnce(&mut UnixSocket) -> T) -> T {
    cpu::without_interrupts(|| {
        let mut guard = socket.lock();
        operation(&mut guard)
    })
}

fn allocate_ring() -> Option<Vec<u8>> {
    let mut ring = Vec::new();
    ring.try_reserve_exact(STREAM_CAPACITY).ok()?;
    ring.resize(STREAM_CAPACITY, 0);
    Some(ring)
}

pub fn wait_all(kind: SocketType, block: bool, flags: u32) -> bool {
    kind == SocketType::Stream && block && flags & MSG_WAITALL != 0 && flags & MSG_PEEK == 0
}

pub fn resolve(
    table: &UnixBindTable,
    kind: SocketType,
    addr: &UnixAddr,
    lookup: impl FnOnce(&[u8]) -> Result<NodeId, Errno>,
) -> Result<SocketRef, Errno> {
    let key = match addr {
        UnixAddr::Unnamed => return Err(EINVAL),
        UnixAddr::Abstract(_) => BindKey::Abstract(kind, Arc::new(addr.clone())),
        UnixAddr::Pathname(path) => BindKey::Node(lookup(path)?),
    };
    table.lookup(&key).ok_or(ECONNREFUSED)
}

impl UnixSocket {
    fn blank(id: usize, kind: SocketType, nonblock: bool) -> Self {
        Self {
            id,
            peer_id: None,
            kind,
            state: ConnState::Unconnected,
            ring: Vec::new(),
            start: 0,
            len: 0,
            packets: match kind {
                SocketType::Datagram => VecDeque::with_capacity(DGRAM_MAX_PACKETS),
                SocketType::Stream => VecDeque::new(),
            },
            packet_bytes: 0,
            shut_rd: false,
            shut_wr: false,
            peer_shut_rd: false,
            peer_shut_wr: false,
            peer_closed: false,
            nonblock,
            peer: None,
            paired: false,
            local: None,
            peer_addr: None,
            binding: None,
            bind_pending: false,
            backlog: 0,
            pending: VecDeque::new(),
        }
    }

    pub fn new(id: usize, kind: SocketType, nonblock: bool) -> SocketRef {
        Arc::new(SpinLock::new(Self::blank(id, kind, nonblock)))
    }

    pub fn pair(
        kind: SocketType,
        first_id: usize,
        second_id: usize,
        nonblock: bool,
    ) -> (SocketRef, SocketRef) {
        let first = Self::new(first_id, kind, nonblock);
        let second = Self::new(second_id, kind, nonblock);
        locked(&first, |socket| {
            socket.state = ConnState::Connected;
            socket.paired = true;
            socket.peer = Some(Arc::downgrade(&second));
            socket.peer_id = Some(second_id);
        });
        locked(&second, |socket| {
            socket.state = ConnState::Connected;
            socket.paired = true;
            socket.peer = Some(Arc::downgrade(&first));
            socket.peer_id = Some(first_id);
        });
        (first, second)
    }

    pub fn id(socket: &SocketRef) -> usize {
        locked(socket, |state| state.id)
    }

    pub fn kind(socket: &SocketRef) -> SocketType {
        locked(socket, |state| state.kind)
    }

    pub fn state(socket: &SocketRef) -> ConnState {
        locked(socket, |state| state.state)
    }

    pub fn nonblock(socket: &SocketRef) -> bool {
        locked(socket, |state| state.nonblock)
    }

    pub fn set_nonblock(socket: &SocketRef, nonblock: bool) {
        locked(socket, |state| state.nonblock = nonblock);
    }

    pub fn local_name(socket: &SocketRef) -> Option<Arc<UnixAddr>> {
        locked(socket, |state| state.local.clone())
    }

    pub fn peer_name(socket: &SocketRef) -> Result<Option<Arc<UnixAddr>>, Errno> {
        let (peer, snapshot) = locked(socket, |state| {
            if state.state != ConnState::Connected {
                return Err(ENOTCONN);
            }
            Ok((
                state.peer.as_ref().and_then(Weak::upgrade),
                state.peer_addr.clone(),
            ))
        })?;
        Ok(match peer {
            Some(peer) => Self::local_name(&peer),
            None => snapshot,
        })
    }

    pub fn bind(
        socket: &SocketRef,
        table: &'static UnixBindTable,
        addr: UnixAddr,
        create: impl FnOnce(&[u8]) -> Result<(NodeId, NodePin), Errno>,
    ) -> Result<(), Errno> {
        if addr == UnixAddr::Unnamed {
            return Err(EINVAL);
        }
        let (kind, id) = locked(socket, |state| {
            if state.local.is_some() || state.bind_pending {
                return Err(EINVAL);
            }
            state.bind_pending = true;
            Ok((state.kind, state.id))
        })?;
        let addr = Arc::new(addr);
        let weak = Arc::downgrade(socket);
        let outcome = match &*addr {
            UnixAddr::Pathname(path) => create(path).and_then(|(node, pin)| {
                table.insert(BindKey::Node(node), id, weak)?;
                Ok(Some(pin))
            }),
            _ => table
                .insert(BindKey::Abstract(kind, addr.clone()), id, weak)
                .map(|()| None),
        };
        let pin = match outcome {
            Ok(pin) => pin,
            Err(error) => {
                locked(socket, |state| state.bind_pending = false);
                return Err(error);
            }
        };
        locked(socket, |state| {
            state.bind_pending = false;
            state.local = Some(addr);
            state.binding = Some(Binding { table, pin });
        });
        Ok(())
    }

    pub fn listen(socket: &SocketRef, backlog: u32) -> Result<(), Errno> {
        let (kind, state, bound) = locked(socket, |state| {
            (state.kind, state.state, state.local.is_some())
        });
        if kind != SocketType::Stream {
            return Err(EOPNOTSUPP);
        }
        if state == ConnState::Connected || !bound {
            return Err(EINVAL);
        }
        let mut queue = None;
        if state != ConnState::Listening {
            let mut fresh = VecDeque::new();
            fresh
                .try_reserve_exact(BACKLOG_MAX + ACCEPT_QUEUE_SPARE)
                .map_err(|_| ENOMEM)?;
            queue = Some(fresh);
        }
        let id = locked(socket, |state| {
            if let Some(queue) = queue.take() {
                state.pending = queue;
            }
            state.state = ConnState::Listening;
            state.backlog = (backlog as usize).clamp(1, BACKLOG_MAX);
            state.id
        });
        notify_wake(id, PipeDirection::Write);
        Ok(())
    }

    pub fn connect_ready(client: &SocketRef, listener: &SocketRef) -> Result<bool, Errno> {
        match Self::state(client) {
            ConnState::Connected => return Err(EISCONN),
            ConnState::Listening => return Err(EINVAL),
            ConnState::Unconnected => {}
        }
        locked(listener, |state| {
            if state.kind != SocketType::Stream {
                Err(EPROTOTYPE)
            } else if state.state != ConnState::Listening {
                Err(ECONNREFUSED)
            } else {
                Ok(state.pending.len() < state.backlog)
            }
        })
    }

    pub fn try_connect(
        client: &SocketRef,
        listener: &SocketRef,
        server: &SocketRef,
    ) -> Result<bool, Errno> {
        let wake = cpu::without_interrupts(|| -> Result<Option<usize>, Errno> {
            if !Self::connect_ready(client, listener)? {
                return Ok(None);
            }
            let (listener_id, listener_name) =
                locked(listener, |state| (state.id, state.local.clone()));
            let (client_id, client_name) = locked(client, |state| (state.id, state.local.clone()));
            let server_id = locked(server, |state| {
                state.state = ConnState::Connected;
                state.paired = true;
                state.peer = Some(Arc::downgrade(client));
                state.peer_id = Some(client_id);
                state.peer_addr = client_name;
                state.local = listener_name.clone();
                state.id
            });
            locked(client, |state| {
                state.state = ConnState::Connected;
                state.paired = true;
                state.peer = Some(Arc::downgrade(server));
                state.peer_id = Some(server_id);
                state.peer_addr = listener_name;
            });
            locked(listener, |state| state.pending.push_back(server.clone()));
            Ok(Some(listener_id))
        })?;
        if let Some(id) = wake {
            notify_wake(id, PipeDirection::Read);
        }
        Ok(wake.is_some())
    }

    pub fn connect_stream<E>(
        client: &SocketRef,
        mut resolve: impl FnMut() -> Result<SocketRef, Errno>,
        make_server: impl FnOnce() -> Result<SocketRef, E>,
        mut wait: impl FnMut(usize, SocketWeak) -> Result<(), E>,
    ) -> Result<(), BlockError<E>> {
        let nonblock = Self::nonblock(client);
        loop {
            let listener = resolve().map_err(BlockError::Errno)?;
            if Self::connect_ready(client, &listener).map_err(BlockError::Errno)? {
                let server = make_server().map_err(BlockError::Wait)?;
                return match Self::try_connect(client, &listener, &server) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(BlockError::Errno(EAGAIN)),
                    Err(error) => Err(BlockError::Errno(error)),
                };
            }
            if nonblock {
                return Err(BlockError::Errno(EAGAIN));
            }
            let id = Self::id(&listener);
            let weak = Arc::downgrade(&listener);
            drop(listener);
            wait(id, weak).map_err(BlockError::Wait)?;
        }
    }

    pub fn try_accept(listener: &SocketRef) -> Result<Option<SocketRef>, Errno> {
        let (server, id) = locked(listener, |state| {
            if state.kind != SocketType::Stream {
                Err(EOPNOTSUPP)
            } else if state.state != ConnState::Listening {
                Err(EINVAL)
            } else {
                Ok((state.pending.pop_front(), state.id))
            }
        })?;
        if server.is_some() {
            notify_wake(id, PipeDirection::Write);
        }
        Ok(server)
    }

    pub fn requeue(listener: &SocketRef, server: SocketRef) {
        let id = locked(listener, |state| {
            state.pending.push_front(server);
            state.id
        });
        notify_wake(id, PipeDirection::Read);
    }

    pub fn acceptable(listener: &SocketRef) -> bool {
        locked(listener, |state| {
            state.state != ConnState::Listening || !state.pending.is_empty()
        })
    }

    pub fn connectable(listener: &SocketRef) -> bool {
        locked(listener, |state| {
            state.state != ConnState::Listening || state.pending.len() < state.backlog
        })
    }

    pub fn connect_datagram(socket: &SocketRef, target: &SocketRef) -> Result<(), Errno> {
        if Self::kind(socket) != SocketType::Datagram || Self::kind(target) != SocketType::Datagram
        {
            return Err(EPROTOTYPE);
        }
        let id = Self::id(socket);
        let (target_id, name, taken) = locked(target, |state| {
            (
                state.id,
                state.local.clone(),
                state.state == ConnState::Connected && state.peer_id != Some(id),
            )
        });
        if taken && target_id != id {
            return Err(EPERM);
        }
        let weak = Arc::downgrade(target);
        let previous = locked(socket, |state| {
            state.state = ConnState::Connected;
            state.paired = false;
            state.peer_id = Some(target_id);
            state.peer_closed = false;
            state.peer_shut_rd = false;
            state.peer_shut_wr = false;
            (
                state.peer.replace(weak),
                core::mem::replace(&mut state.peer_addr, name),
            )
        });
        drop(previous);
        Ok(())
    }

    pub fn disconnect_datagram(socket: &SocketRef) {
        let previous = locked(socket, |state| {
            state.state = ConnState::Unconnected;
            state.paired = false;
            state.peer_id = None;
            state.peer_closed = false;
            state.peer_shut_rd = false;
            state.peer_shut_wr = false;
            (state.peer.take(), state.peer_addr.take())
        });
        drop(previous);
    }

    fn peer_of(socket: &SocketRef) -> Option<SocketRef> {
        locked(socket, |state| state.peer.as_ref().and_then(Weak::upgrade))
    }

    fn rx_ready(&self) -> bool {
        match self.kind {
            SocketType::Stream => self.len > 0,
            SocketType::Datagram => !self.packets.is_empty(),
        }
    }

    fn eof(&self) -> bool {
        self.shut_rd || self.peer_closed || self.peer_shut_wr
    }

    fn read_ready(&self) -> bool {
        match self.state {
            ConnState::Connected => self.rx_ready() || self.eof(),
            ConnState::Unconnected => {
                self.kind == SocketType::Stream || self.rx_ready() || self.shut_rd
            }
            ConnState::Listening => !self.pending.is_empty(),
        }
    }

    fn send_fails(&self) -> bool {
        self.shut_wr || (self.paired && (self.peer_closed || self.peer_shut_rd))
    }

    fn has_room(&self, incoming: usize) -> bool {
        match self.kind {
            SocketType::Stream => self.len < STREAM_CAPACITY,
            SocketType::Datagram => {
                self.packets.len() < DGRAM_MAX_PACKETS
                    && self.packet_bytes + incoming <= DGRAM_MAX_BYTES
            }
        }
    }

    fn ring_push(&mut self, data: &[u8]) -> usize {
        let capacity = self.ring.len();
        let count = data.len().min(capacity - self.len);
        for (index, byte) in data.iter().take(count).enumerate() {
            let tail = (self.start + self.len + index) % capacity;
            self.ring[tail] = *byte;
        }
        self.len += count;
        count
    }

    fn ring_pop(&mut self, out: &mut [u8], consume: bool) -> usize {
        let capacity = self.ring.len();
        let count = out.len().min(self.len);
        for (index, byte) in out.iter_mut().take(count).enumerate() {
            *byte = self.ring[(self.start + index) % capacity];
        }
        if consume {
            self.start = (self.start + count) % capacity;
            self.len -= count;
        }
        count
    }

    fn enqueue(
        &mut self,
        data: &[u8],
        sender: usize,
        spare_ring: &mut Option<Vec<u8>>,
        packet: &mut Option<Packet>,
    ) -> SendOutcome {
        if self.shut_rd {
            return SendOutcome::BrokenPipe;
        }
        match self.kind {
            SocketType::Stream => {
                if data.is_empty() {
                    return SendOutcome::Sent(0);
                }
                if self.ring.is_empty() {
                    match spare_ring.take() {
                        Some(ring) => self.ring = ring,
                        None => return SendOutcome::NoMemory,
                    }
                }
                if self.len == STREAM_CAPACITY {
                    return SendOutcome::WouldBlock;
                }
                SendOutcome::Sent(self.ring_push(data))
            }
            SocketType::Datagram => {
                if self.state == ConnState::Connected && self.peer_id != Some(sender) {
                    return SendOutcome::NotPermitted;
                }
                if data.len() > DGRAM_MAX_BYTES {
                    return SendOutcome::TooBig;
                }
                if !self.has_room(data.len()) {
                    return SendOutcome::WouldBlock;
                }
                match packet.take() {
                    Some(packet) => {
                        self.packet_bytes += packet.data.len();
                        self.packets.push_back(packet);
                        SendOutcome::Sent(data.len())
                    }
                    None => SendOutcome::NoMemory,
                }
            }
        }
    }

    fn deliver(
        target: &SocketRef,
        data: &[u8],
        sender: usize,
        source: Option<Arc<UnixAddr>>,
    ) -> SendOutcome {
        let (kind, target_id) = locked(target, |state| (state.kind, state.id));
        if kind == SocketType::Datagram && data.len() > DGRAM_MAX_BYTES {
            return SendOutcome::TooBig;
        }
        let mut spare_ring = None;
        let mut packet = None;
        match kind {
            SocketType::Stream => {
                if !data.is_empty() && locked(target, |state| state.ring.is_empty()) {
                    spare_ring = allocate_ring();
                    if spare_ring.is_none() {
                        return SendOutcome::NoMemory;
                    }
                }
            }
            SocketType::Datagram => {
                let mut buffer = Vec::new();
                if buffer.try_reserve_exact(data.len()).is_err() {
                    return SendOutcome::NoMemory;
                }
                buffer.extend_from_slice(data);
                packet = Some(Packet {
                    data: buffer,
                    source,
                });
            }
        }
        let outcome = locked(target, |state| {
            state.enqueue(data, sender, &mut spare_ring, &mut packet)
        });
        let notify = match outcome {
            SendOutcome::Sent(count) => count > 0 || kind == SocketType::Datagram,
            _ => false,
        };
        if notify {
            notify_wake(target_id, PipeDirection::Read);
        }
        outcome
    }

    pub fn send(socket: &SocketRef, data: &[u8], flags: u32) -> SendOutcome {
        let _ = flags;
        let plan = locked(socket, |state| {
            if state.state != ConnState::Connected {
                return Err(SendOutcome::NotConnected);
            }
            if state.send_fails() {
                return Err(SendOutcome::BrokenPipe);
            }
            match state.peer.as_ref().and_then(Weak::upgrade) {
                Some(peer) => Ok((peer, state.id, state.local.clone())),
                None if state.paired => Err(SendOutcome::BrokenPipe),
                None => Err(SendOutcome::Refused),
            }
        });
        match plan {
            Ok((peer, id, source)) => Self::deliver(&peer, data, id, source),
            Err(SendOutcome::Refused) => {
                Self::disconnect_datagram(socket);
                SendOutcome::Refused
            }
            Err(outcome) => outcome,
        }
    }

    pub fn send_to(
        socket: &SocketRef,
        target: &SocketRef,
        data: &[u8],
        flags: u32,
    ) -> SendOutcome {
        let _ = flags;
        if Self::kind(target) != SocketType::Datagram {
            return SendOutcome::WrongType;
        }
        let plan = locked(socket, |state| {
            if state.shut_wr {
                return None;
            }
            Some((state.id, state.local.clone()))
        });
        match plan {
            Some((id, source)) => Self::deliver(target, data, id, source),
            None => SendOutcome::BrokenPipe,
        }
    }

    pub fn send_datagram_to<E>(
        socket: &SocketRef,
        data: &[u8],
        flags: u32,
        mut resolve: impl FnMut() -> Result<SocketRef, Errno>,
        mut wait: impl FnMut(usize, SocketWeak) -> Result<(), E>,
    ) -> Result<SendOutcome, BlockError<E>> {
        let block = should_block(Self::nonblock(socket), flags);
        loop {
            let target = resolve().map_err(BlockError::Errno)?;
            let outcome = Self::send_to(socket, &target, data, flags);
            if outcome != SendOutcome::WouldBlock || !block {
                return Ok(outcome);
            }
            let id = Self::id(&target);
            let weak = Arc::downgrade(&target);
            drop(target);
            wait(id, weak).map_err(BlockError::Wait)?;
        }
    }

    pub fn has_space(target: &SocketRef, size: usize) -> bool {
        locked(target, |state| state.shut_rd || state.has_room(size))
    }

    pub fn recv(socket: &SocketRef, buffer: &mut [u8], flags: u32) -> RecvOutcome {
        Self::recv_from(socket, buffer, flags).0
    }

    pub fn recv_from(
        socket: &SocketRef,
        buffer: &mut [u8],
        flags: u32,
    ) -> (RecvOutcome, Option<Arc<UnixAddr>>) {
        let peek = flags & MSG_PEEK != 0;
        let (outcome, source, wake, discarded) = locked(socket, |state| {
            if state.state != ConnState::Connected
                && !(state.kind == SocketType::Datagram && state.state == ConnState::Unconnected)
            {
                return (RecvOutcome::NotConnected, None, None, None);
            }
            let empty = if state.eof() {
                RecvOutcome::Eof
            } else {
                RecvOutcome::WouldBlock
            };
            match state.kind {
                SocketType::Stream => {
                    if buffer.is_empty() {
                        return (RecvOutcome::Data(0), None, None, None);
                    }
                    if state.len == 0 {
                        return (empty, None, None, None);
                    }
                    let count = state.ring_pop(buffer, !peek);
                    let wake = if peek { None } else { state.peer_id };
                    (RecvOutcome::Data(count), None, wake, None)
                }
                SocketType::Datagram => {
                    let Some(front) = state.packets.front() else {
                        return (empty, None, None, None);
                    };
                    let count = buffer.len().min(front.data.len());
                    buffer[..count].copy_from_slice(&front.data[..count]);
                    let source = front.source.clone();
                    if peek {
                        (RecvOutcome::Data(count), source, None, None)
                    } else {
                        let packet = state.packets.pop_front();
                        state.packet_bytes -= packet.as_ref().map_or(0, |packet| packet.data.len());
                        (RecvOutcome::Data(count), source, Some(state.id), packet)
                    }
                }
            }
        });
        if let Some(id) = wake {
            notify_wake(id, PipeDirection::Write);
        }
        drop(discarded);
        (outcome, source)
    }

    pub fn receive<E>(
        socket: &SocketRef,
        flags: u32,
        len: usize,
        bounce: &mut [u8],
        mut sink: impl FnMut(usize, &[u8]),
        mut wait: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<Received, BlockError<E>> {
        let block = should_block(Self::nonblock(socket), flags);
        let fill = wait_all(Self::kind(socket), block, flags);
        let mut total = 0;
        let mut source = None;
        loop {
            let take = (len - total).min(bounce.len());
            let (outcome, from) = Self::recv_from(socket, &mut bounce[..take], flags);
            let failure = match outcome {
                RecvOutcome::Data(count) => {
                    sink(total, &bounce[..count]);
                    total += count;
                    source = from;
                    if !fill || count == 0 || total >= len {
                        break;
                    }
                    continue;
                }
                RecvOutcome::Eof => break,
                RecvOutcome::NotConnected => BlockError::Errno(ENOTCONN),
                RecvOutcome::WouldBlock if !block => BlockError::Errno(EAGAIN),
                RecvOutcome::WouldBlock => match wait(total) {
                    Ok(()) => continue,
                    Err(error) => BlockError::Wait(error),
                },
            };
            if total == 0 {
                return Err(failure);
            }
            break;
        }
        Ok(Received {
            count: total,
            source,
        })
    }

    pub fn shutdown(socket: &SocketRef, how: u32) -> Result<(), SocketError> {
        if how > SHUT_RDWR {
            return Err(SocketError::BadHow);
        }
        let reading = how == SHUT_RD || how == SHUT_RDWR;
        let writing = how == SHUT_WR || how == SHUT_RDWR;
        let (id, kind, peer_id, peer) = locked(socket, |state| {
            if state.state != ConnState::Connected {
                return Err(SocketError::NotConnected);
            }
            if reading {
                state.shut_rd = true;
            }
            if writing {
                state.shut_wr = true;
            }
            let peer = if state.paired {
                state.peer.as_ref().and_then(Weak::upgrade)
            } else {
                None
            };
            Ok((state.id, state.kind, state.peer_id, peer))
        })?;
        let mutual = peer.as_ref().map_or(false, |peer| {
            locked(peer, |state| {
                if state.peer_id != Some(id) {
                    return false;
                }
                if reading {
                    state.peer_shut_rd = true;
                }
                if writing {
                    state.peer_shut_wr = true;
                }
                true
            })
        });
        let other = if mutual { peer_id } else { None };
        if reading {
            notify_wake(id, PipeDirection::Read);
            if kind == SocketType::Datagram {
                notify_wake(id, PipeDirection::Write);
            }
            if let Some(other) = other {
                notify_wake(other, PipeDirection::Write);
            }
        }
        if writing {
            notify_wake(id, PipeDirection::Write);
            if let (SocketType::Datagram, Some(peer_id)) = (kind, peer_id) {
                notify_wake(peer_id, PipeDirection::Write);
            }
            if let Some(other) = other {
                notify_wake(other, PipeDirection::Read);
            }
        }
        drop(peer);
        Ok(())
    }

    pub fn readable(socket: &SocketRef) -> bool {
        locked(socket, |state| state.read_ready())
    }

    pub fn write_wait_id(socket: &SocketRef) -> usize {
        locked(socket, |state| match (state.kind, state.peer_id) {
            (SocketType::Datagram, Some(peer_id)) => peer_id,
            _ => state.id,
        })
    }

    pub fn writable(socket: &SocketRef, size: usize) -> bool {
        let (blocked_forever, kind) = locked(socket, |state| {
            (
                state.state != ConnState::Connected || state.send_fails(),
                state.kind,
            )
        });
        if blocked_forever {
            return true;
        }
        match Self::peer_of(socket) {
            Some(peer) => {
                let incoming = if kind == SocketType::Datagram { size } else { 0 };
                Self::has_space(&peer, incoming)
            }
            None => true,
        }
    }

    pub fn poll_events(socket: &SocketRef, events: i16) -> i16 {
        let (state, readable, hup, send_fails) = locked(socket, |state| {
            let readable = match state.state {
                ConnState::Unconnected => state.kind == SocketType::Datagram && state.rx_ready(),
                _ => state.read_ready(),
            };
            (
                state.state,
                readable,
                state.peer_closed || (state.shut_rd && state.shut_wr),
                state.send_fails(),
            )
        });
        let mut revents: i16 = 0;
        if readable {
            revents |= POLLIN | POLLRDNORM;
        }
        match state {
            ConnState::Unconnected => revents |= POLLOUT | POLLWRNORM,
            ConnState::Listening => {}
            ConnState::Connected => {
                if hup {
                    revents |= POLLHUP;
                }
                if send_fails || Self::writable(socket, 0) {
                    revents |= POLLOUT | POLLWRNORM;
                }
            }
        }
        revents & (events | POLLERR | POLLHUP)
    }
}

impl Drop for UnixSocket {
    fn drop(&mut self) {
        let pin = self.binding.take().and_then(|binding| {
            binding.table.remove(self.id);
            binding.pin
        });
        let peer = self.peer.take().and_then(|weak| weak.upgrade());
        if let (true, Some(peer)) = (self.paired, &peer) {
            let mutual = locked(peer, |state| {
                let mutual = state.peer_id == Some(self.id);
                if mutual {
                    state.peer_closed = true;
                }
                mutual
            });
            if let (true, Some(peer_id)) = (mutual, self.peer_id) {
                notify_wake(peer_id, PipeDirection::Read);
                notify_wake(peer_id, PipeDirection::Write);
            }
        }
        drop(peer);
        drop(core::mem::take(&mut self.pending));
        if self.kind == SocketType::Datagram || self.state == ConnState::Listening {
            notify_wake(self.id, PipeDirection::Read);
            notify_wake(self.id, PipeDirection::Write);
        }
        notify_release(self.id);
        drop(pin);
    }
}
