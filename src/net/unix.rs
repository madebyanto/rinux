#![allow(dead_code)]

use crate::arch::x86_64::cpu;
use crate::fs::pipe::{notify_release, notify_wake, PipeDirection};
use crate::fs::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT, POLLRDNORM, POLLWRNORM};
use crate::sync::SpinLock;
use crate::syscall::abi::{
    AF_UNIX, EAFNOSUPPORT, EINVAL, EMSGSIZE, ENOTCONN, EPROTONOSUPPORT, ESOCKTNOSUPPORT,
    MSG_DONTWAIT, MSG_NOSIGNAL, MSG_PEEK, SHUT_RD, SHUT_RDWR, SHUT_WR, SOCK_CLOEXEC, SOCK_DGRAM,
    SOCK_NONBLOCK, SOCK_STREAM, SOCK_TYPE_MASK,
};
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

pub const STREAM_CAPACITY: usize = 64 * 1024;
pub const DGRAM_MAX_BYTES: usize = 64 * 1024;
pub const DGRAM_MAX_PACKETS: usize = 64;
pub const MSG_KNOWN: u32 = MSG_PEEK | MSG_DONTWAIT | MSG_NOSIGNAL;

pub type SocketRef = Arc<SpinLock<UnixSocket>>;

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvOutcome {
    Data(usize),
    Eof,
    WouldBlock,
    NotConnected,
}

pub struct UnixSocket {
    id: usize,
    peer_id: Option<usize>,
    kind: SocketType,
    state: ConnState,
    ring: Vec<u8>,
    start: usize,
    len: usize,
    packets: VecDeque<Vec<u8>>,
    packet_bytes: usize,
    shut_rd: bool,
    shut_wr: bool,
    peer_shut_rd: bool,
    peer_shut_wr: bool,
    peer_closed: bool,
    nonblock: bool,
    peer: Option<Weak<SpinLock<UnixSocket>>>,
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
            socket.peer = Some(Arc::downgrade(&second));
            socket.peer_id = Some(second_id);
        });
        locked(&second, |socket| {
            socket.state = ConnState::Connected;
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
            ConnState::Unconnected => self.kind == SocketType::Stream || self.rx_ready(),
            ConnState::Listening => false,
        }
    }

    fn send_blocked_forever(&self) -> bool {
        self.state != ConnState::Connected
            || self.shut_wr
            || self.peer_closed
            || self.peer_shut_rd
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

    fn enqueue(&mut self, data: &[u8], spare_ring: &mut Option<Vec<u8>>, packet: &mut Option<Vec<u8>>) -> SendOutcome {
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
                if data.len() > DGRAM_MAX_BYTES {
                    return SendOutcome::TooBig;
                }
                if !self.has_room(data.len()) {
                    return SendOutcome::WouldBlock;
                }
                match packet.take() {
                    Some(buffer) => {
                        self.packet_bytes += buffer.len();
                        self.packets.push_back(buffer);
                        SendOutcome::Sent(data.len())
                    }
                    None => SendOutcome::NoMemory,
                }
            }
        }
    }

    pub fn send(socket: &SocketRef, data: &[u8], flags: u32) -> SendOutcome {
        let _ = flags;
        let plan = locked(socket, |state| {
            if state.state != ConnState::Connected {
                return Err(SendOutcome::NotConnected);
            }
            if state.shut_wr || state.peer_closed || state.peer_shut_rd {
                return Err(SendOutcome::BrokenPipe);
            }
            match state.peer.as_ref().and_then(Weak::upgrade) {
                Some(peer) => Ok((peer, state.kind, state.peer_id)),
                None => Err(SendOutcome::BrokenPipe),
            }
        });
        let (peer, kind, peer_id) = match plan {
            Ok(plan) => plan,
            Err(outcome) => return outcome,
        };
        if kind == SocketType::Datagram && data.len() > DGRAM_MAX_BYTES {
            return SendOutcome::TooBig;
        }
        let mut spare_ring = None;
        let mut packet = None;
        match kind {
            SocketType::Stream => {
                if !data.is_empty() && locked(&peer, |state| state.ring.is_empty()) {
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
                packet = Some(buffer);
            }
        }
        let outcome = locked(&peer, |state| state.enqueue(data, &mut spare_ring, &mut packet));
        let notify = match outcome {
            SendOutcome::Sent(count) => count > 0 || kind == SocketType::Datagram,
            _ => false,
        };
        if notify {
            if let Some(id) = peer_id {
                notify_wake(id, PipeDirection::Read);
            }
        }
        drop(spare_ring);
        drop(packet);
        drop(peer);
        outcome
    }

    pub fn recv(socket: &SocketRef, buffer: &mut [u8], flags: u32) -> RecvOutcome {
        let peek = flags & MSG_PEEK != 0;
        let (outcome, wake_peer, discarded) = locked(socket, |state| {
            if state.state != ConnState::Connected
                && !(state.kind == SocketType::Datagram && state.state == ConnState::Unconnected)
            {
                return (RecvOutcome::NotConnected, None, None);
            }
            match state.kind {
                SocketType::Stream => {
                    if buffer.is_empty() {
                        return (RecvOutcome::Data(0), None, None);
                    }
                    if state.len == 0 {
                        let outcome = if state.eof() {
                            RecvOutcome::Eof
                        } else {
                            RecvOutcome::WouldBlock
                        };
                        return (outcome, None, None);
                    }
                    let count = state.ring_pop(buffer, !peek);
                    let wake = if peek { None } else { state.peer_id };
                    (RecvOutcome::Data(count), wake, None)
                }
                SocketType::Datagram => {
                    if state.packets.is_empty() {
                        let outcome = if state.eof() {
                            RecvOutcome::Eof
                        } else {
                            RecvOutcome::WouldBlock
                        };
                        return (outcome, None, None);
                    }
                    let (count, taken) = {
                        let front = &state.packets[0];
                        let count = buffer.len().min(front.len());
                        buffer[..count].copy_from_slice(&front[..count]);
                        (count, front.len())
                    };
                    if peek {
                        (RecvOutcome::Data(count), None, None)
                    } else {
                        let packet = state.packets.pop_front();
                        state.packet_bytes -= taken;
                        (RecvOutcome::Data(count), state.peer_id, packet)
                    }
                }
            }
        });
        if let Some(id) = wake_peer {
            notify_wake(id, PipeDirection::Write);
        }
        drop(discarded);
        outcome
    }

    pub fn shutdown(socket: &SocketRef, how: u32) -> Result<(), SocketError> {
        if how > SHUT_RDWR {
            return Err(SocketError::BadHow);
        }
        let reading = how == SHUT_RD || how == SHUT_RDWR;
        let writing = how == SHUT_WR || how == SHUT_RDWR;
        let (id, peer_id, peer) = locked(socket, |state| {
            if state.state != ConnState::Connected {
                return Err(SocketError::NotConnected);
            }
            if reading {
                state.shut_rd = true;
            }
            if writing {
                state.shut_wr = true;
            }
            Ok((state.id, state.peer_id, state.peer.as_ref().and_then(Weak::upgrade)))
        })?;
        if let Some(peer) = &peer {
            locked(peer, |state| {
                if reading {
                    state.peer_shut_rd = true;
                }
                if writing {
                    state.peer_shut_wr = true;
                }
            });
        }
        if reading {
            notify_wake(id, PipeDirection::Read);
            if let Some(peer_id) = peer_id {
                notify_wake(peer_id, PipeDirection::Write);
            }
        }
        if writing {
            notify_wake(id, PipeDirection::Write);
            if let Some(peer_id) = peer_id {
                notify_wake(peer_id, PipeDirection::Read);
            }
        }
        drop(peer);
        Ok(())
    }

    pub fn readable(socket: &SocketRef) -> bool {
        locked(socket, |state| state.read_ready())
    }

    pub fn writable(socket: &SocketRef, size: usize) -> bool {
        let (blocked_forever, kind) = locked(socket, |state| (state.send_blocked_forever(), state.kind));
        if blocked_forever {
            return true;
        }
        match Self::peer_of(socket) {
            Some(peer) => {
                let incoming = if kind == SocketType::Datagram { size } else { 0 };
                locked(&peer, |state| state.has_room(incoming))
            }
            None => true,
        }
    }

    pub fn poll_events(socket: &SocketRef, events: i16) -> i16 {
        let (state, kind, readable, hup, send_fails) = locked(socket, |state| {
            (
                state.state,
                state.kind,
                state.read_ready() && state.state == ConnState::Connected,
                state.peer_closed || (state.shut_rd && state.shut_wr),
                state.shut_wr || state.peer_shut_rd || state.peer_closed,
            )
        });
        let mut revents: i16 = 0;
        match state {
            ConnState::Unconnected => {
                revents |= POLLOUT | POLLWRNORM;
            }
            ConnState::Listening => {}
            ConnState::Connected => {
                if readable {
                    revents |= POLLIN | POLLRDNORM;
                }
                if hup {
                    revents |= POLLHUP;
                }
                if send_fails || Self::writable(socket, 0) {
                    revents |= POLLOUT | POLLWRNORM;
                }
            }
        }
        let _ = kind;
        revents & (events | POLLERR | POLLHUP)
    }
}

impl Drop for UnixSocket {
    fn drop(&mut self) {
        let peer = self.peer.take().and_then(|weak| weak.upgrade());
        if let Some(peer) = &peer {
            locked(peer, |state| state.peer_closed = true);
            if let Some(peer_id) = self.peer_id {
                notify_wake(peer_id, PipeDirection::Read);
                notify_wake(peer_id, PipeDirection::Write);
            }
        }
        drop(peer);
        notify_release(self.id);
    }
}
