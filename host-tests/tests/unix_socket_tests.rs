use std::sync::Mutex;

use hosttest::fs::fd::{FdEntry, FdTable};
use hosttest::fs::pipe::{set_hooks, PipeDirection};
use hosttest::fs::poll::*;
use hosttest::net::unix::*;
use hosttest::syscall_abi::*;

fn stream_pair() -> (SocketRef, SocketRef) {
    UnixSocket::pair(SocketType::Stream, 1, 2, false)
}

fn dgram_pair() -> (SocketRef, SocketRef) {
    UnixSocket::pair(SocketType::Datagram, 3, 4, false)
}

fn read_all(socket: &SocketRef, capacity: usize) -> Vec<u8> {
    let mut buffer = vec![0u8; capacity];
    match UnixSocket::recv(socket, &mut buffer, 0) {
        RecvOutcome::Data(count) => buffer[..count].to_vec(),
        other => panic!("expected data, got {other:?}"),
    }
}

#[test]
fn socket_arguments_accept_unix_stream_and_dgram() {
    let stream = parse_socket_args(AF_UNIX, SOCK_STREAM, 0).unwrap();
    assert_eq!(stream.kind, SocketType::Stream);
    assert!(!stream.nonblock && !stream.cloexec);
    let dgram = parse_socket_args(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0).unwrap();
    assert_eq!(dgram.kind, SocketType::Datagram);
    assert!(dgram.nonblock && dgram.cloexec);
    assert_eq!(parse_socket_args(AF_LOCAL, SOCK_STREAM, 0), Ok(stream));
}

#[test]
fn socket_arguments_reject_unsupported_values() {
    assert_eq!(parse_socket_args(AF_INET, SOCK_STREAM, 0), Err(SocketError::BadFamily));
    assert_eq!(parse_socket_args(0, SOCK_STREAM, 0), Err(SocketError::BadFamily));
    assert_eq!(parse_socket_args(AF_UNIX, SOCK_STREAM, 6), Err(SocketError::BadProtocol));
    assert_eq!(parse_socket_args(AF_UNIX, SOCK_DGRAM, 1), Err(SocketError::BadProtocol));
    assert_eq!(parse_socket_args(AF_UNIX, SOCK_SEQPACKET, 0), Err(SocketError::BadType));
    assert_eq!(parse_socket_args(AF_UNIX, 3, 0), Err(SocketError::BadType));
    assert_eq!(parse_socket_args(AF_UNIX, 0, 0), Err(SocketError::BadFlags));
    assert_eq!(parse_socket_args(AF_UNIX, 11, 0), Err(SocketError::BadFlags));
    assert_eq!(parse_socket_args(AF_UNIX, SOCK_STREAM | 0x10000, 0), Err(SocketError::BadFlags));
    assert_eq!(parse_socket_args(AF_UNIX, SOCK_STREAM | (1 << 40), 0), Err(SocketError::BadFlags));
}

#[test]
fn socket_errors_map_to_linux_errno() {
    assert_eq!(SocketError::BadFamily.errno(), EAFNOSUPPORT);
    assert_eq!(SocketError::BadProtocol.errno(), EPROTONOSUPPORT);
    assert_eq!(SocketError::BadType.errno(), ESOCKTNOSUPPORT);
    assert_eq!(SocketError::BadFlags.errno(), EINVAL);
    assert_eq!(SocketError::BadHow.errno(), EINVAL);
    assert_eq!(SocketError::NotConnected.errno(), ENOTCONN);
    assert_eq!(SocketError::MessageSize.errno(), EMSGSIZE);
}

#[test]
fn flag_helpers_follow_msg_semantics() {
    assert!(should_block(false, 0));
    assert!(!should_block(true, 0));
    assert!(!should_block(false, MSG_DONTWAIT));
    assert!(flags_supported(MSG_PEEK | MSG_DONTWAIT | MSG_NOSIGNAL));
    assert!(!flags_supported(0x1));
    assert!(flags_supported(MSG_WAITALL));
    assert!(!flags_supported(0x2000));
    assert!(raises_sigpipe(0));
    assert!(!raises_sigpipe(MSG_NOSIGNAL));
}

#[test]
fn stream_pair_is_bidirectional() {
    let (a, b) = stream_pair();
    assert_eq!(UnixSocket::send(&a, b"ping", 0), SendOutcome::Sent(4));
    assert_eq!(UnixSocket::send(&b, b"pong!", 0), SendOutcome::Sent(5));
    assert_eq!(read_all(&b, 16), b"ping");
    assert_eq!(read_all(&a, 16), b"pong!");
    assert_eq!(UnixSocket::state(&a), ConnState::Connected);
    assert_eq!(UnixSocket::kind(&b), SocketType::Stream);
}

#[test]
fn stream_reads_are_partial_and_ordered() {
    let (a, b) = stream_pair();
    UnixSocket::send(&a, b"hello", 0);
    UnixSocket::send(&a, b" world", 0);
    assert_eq!(read_all(&b, 3), b"hel");
    assert_eq!(read_all(&b, 4), b"lo w");
    assert_eq!(read_all(&b, 100), b"orld");
}

#[test]
fn stream_peek_does_not_consume() {
    let (a, b) = stream_pair();
    UnixSocket::send(&a, b"abcdef", 0);
    let mut buffer = [0u8; 4];
    assert_eq!(UnixSocket::recv(&b, &mut buffer, MSG_PEEK), RecvOutcome::Data(4));
    assert_eq!(&buffer, b"abcd");
    assert_eq!(UnixSocket::recv(&b, &mut buffer, MSG_PEEK), RecvOutcome::Data(4));
    assert_eq!(read_all(&b, 100), b"abcdef");
}

#[test]
fn empty_stream_would_block_and_empty_buffer_reads_zero() {
    let (a, b) = stream_pair();
    let mut buffer = [0u8; 8];
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::WouldBlock);
    assert_eq!(UnixSocket::recv(&b, &mut [], 0), RecvOutcome::Data(0));
    assert_eq!(UnixSocket::send(&a, b"", 0), SendOutcome::Sent(0));
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::WouldBlock);
}

#[test]
fn full_stream_buffer_blocks_until_the_reader_drains_it() {
    let (a, b) = stream_pair();
    let chunk = vec![7u8; 16 * 1024];
    for _ in 0..4 {
        assert_eq!(UnixSocket::send(&a, &chunk, 0), SendOutcome::Sent(chunk.len()));
    }
    assert_eq!(UnixSocket::send(&a, b"x", 0), SendOutcome::WouldBlock);
    assert!(!UnixSocket::writable(&a, 1));
    assert_eq!(read_all(&b, 10).len(), 10);
    assert!(UnixSocket::writable(&a, 1));
    assert_eq!(UnixSocket::send(&a, &[1u8; 32], 0), SendOutcome::Sent(10));
    assert_eq!(UnixSocket::send(&a, b"x", 0), SendOutcome::WouldBlock);
}

#[test]
fn stream_capacity_is_sixty_four_kib_per_direction() {
    assert_eq!(STREAM_CAPACITY, 64 * 1024);
    let (a, b) = stream_pair();
    let big = vec![9u8; STREAM_CAPACITY + 100];
    assert_eq!(UnixSocket::send(&a, &big, 0), SendOutcome::Sent(STREAM_CAPACITY));
    assert_eq!(UnixSocket::send(&b, b"reply", 0), SendOutcome::Sent(5));
    assert_eq!(read_all(&a, 16), b"reply");
}

#[test]
fn ring_wraps_around_without_corruption() {
    let (a, b) = stream_pair();
    let mut expected = 0u8;
    let mut next = 0u8;
    for round in 0..40 {
        let size = 30_000 + round * 7;
        let data: Vec<u8> = (0..size).map(|_| { let v = next; next = next.wrapping_add(1); v }).collect();
        let mut offset = 0;
        while offset < data.len() {
            match UnixSocket::send(&a, &data[offset..], 0) {
                SendOutcome::Sent(count) => offset += count,
                SendOutcome::WouldBlock => {
                    let chunk = read_all(&b, 20_000);
                    for byte in chunk {
                        assert_eq!(byte, expected);
                        expected = expected.wrapping_add(1);
                    }
                }
                other => panic!("{other:?}"),
            }
        }
    }
    loop {
        let mut buffer = vec![0u8; 20_000];
        match UnixSocket::recv(&b, &mut buffer, 0) {
            RecvOutcome::Data(count) => {
                for byte in &buffer[..count] {
                    assert_eq!(*byte, expected);
                    expected = expected.wrapping_add(1);
                }
            }
            RecvOutcome::WouldBlock => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(expected, next);
}

#[test]
fn closing_the_peer_gives_eof_after_the_data_and_epipe_on_write() {
    let (a, b) = stream_pair();
    UnixSocket::send(&a, b"last", 0);
    drop(a);
    assert!(UnixSocket::readable(&b));
    assert_eq!(read_all(&b, 16), b"last");
    let mut buffer = [0u8; 4];
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::Eof);
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::Eof);
    assert_eq!(UnixSocket::send(&b, b"x", 0), SendOutcome::BrokenPipe);
}

#[test]
fn a_socket_stays_open_until_every_descriptor_is_closed() {
    let (a, b) = stream_pair();
    let mut table = FdTable::new();
    let fd = table.install(FdEntry::Socket(a.clone())).unwrap();
    drop(a);
    let duplicate = table.duplicate_lowest(fd, 10, 0).unwrap();
    assert_eq!(table.entry(fd).unwrap(), table.entry(duplicate.fd).unwrap());
    drop(table.take(fd).unwrap());
    let mut buffer = [0u8; 4];
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::WouldBlock);
    assert_eq!(UnixSocket::send(&b, b"hi", 0), SendOutcome::Sent(2));
    drop(table.take(duplicate.fd).unwrap());
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::Eof);
}

#[test]
fn nonblock_is_shared_by_every_clone_of_the_entry() {
    let (a, _b) = stream_pair();
    let mut table = FdTable::new();
    let fd = table.install(FdEntry::Socket(a)).unwrap();
    let duplicate = table.duplicate_lowest(fd, 10, 0).unwrap();
    let FdEntry::Socket(first) = table.entry(fd).unwrap() else { panic!() };
    let FdEntry::Socket(second) = table.entry(duplicate.fd).unwrap() else { panic!() };
    assert!(!UnixSocket::nonblock(&second));
    UnixSocket::set_nonblock(&first, true);
    assert!(UnixSocket::nonblock(&second));
}

#[test]
fn close_on_exec_is_tracked_per_descriptor() {
    let (a, b) = stream_pair();
    let mut table = FdTable::new();
    let first = table.install(FdEntry::Socket(a)).unwrap();
    let second = table.install(FdEntry::Socket(b)).unwrap();
    table.set_fd_flags(first, 1).unwrap();
    assert_eq!(table.fd_flags(first).unwrap(), 1);
    assert_eq!(table.fd_flags(second).unwrap(), 0);
    let closed = table.take_cloexec();
    assert_eq!(closed.len(), 1);
    assert!(table.entry(second).is_ok());
}

#[test]
fn datagrams_keep_their_boundaries() {
    let (a, b) = dgram_pair();
    UnixSocket::send(&a, b"one", 0);
    UnixSocket::send(&a, b"three", 0);
    UnixSocket::send(&a, b"", 0);
    assert_eq!(read_all(&b, 64), b"one");
    assert_eq!(read_all(&b, 64), b"three");
    assert_eq!(read_all(&b, 64), b"");
    let mut buffer = [0u8; 8];
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::WouldBlock);
}

#[test]
fn a_short_buffer_truncates_the_datagram_and_discards_the_rest() {
    let (a, b) = dgram_pair();
    UnixSocket::send(&a, b"abcdefgh", 0);
    UnixSocket::send(&a, b"next", 0);
    assert_eq!(read_all(&b, 3), b"abc");
    assert_eq!(read_all(&b, 64), b"next");
}

#[test]
fn datagram_peek_keeps_the_packet_queued() {
    let (a, b) = dgram_pair();
    UnixSocket::send(&a, b"packet", 0);
    let mut buffer = [0u8; 16];
    assert_eq!(UnixSocket::recv(&b, &mut buffer, MSG_PEEK), RecvOutcome::Data(6));
    assert_eq!(UnixSocket::recv(&b, &mut buffer, MSG_PEEK), RecvOutcome::Data(6));
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::Data(6));
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::WouldBlock);
}

#[test]
fn oversized_datagram_is_rejected_and_the_queue_is_bounded() {
    let (a, b) = dgram_pair();
    let huge = vec![0u8; DGRAM_MAX_BYTES + 1];
    assert_eq!(UnixSocket::send(&a, &huge, 0), SendOutcome::TooBig);
    let exact = vec![1u8; DGRAM_MAX_BYTES];
    assert_eq!(UnixSocket::send(&a, &exact, 0), SendOutcome::Sent(DGRAM_MAX_BYTES));
    assert_eq!(UnixSocket::send(&a, b"x", 0), SendOutcome::WouldBlock);
    assert_eq!(read_all(&b, DGRAM_MAX_BYTES).len(), DGRAM_MAX_BYTES);
    for _ in 0..DGRAM_MAX_PACKETS {
        assert_eq!(UnixSocket::send(&a, b"p", 0), SendOutcome::Sent(1));
    }
    assert_eq!(UnixSocket::send(&a, b"p", 0), SendOutcome::WouldBlock);
    assert!(!UnixSocket::writable(&a, 1));
    read_all(&b, 1);
    assert!(UnixSocket::writable(&a, 1));
}

#[test]
fn shutdown_write_gives_the_peer_eof_but_keeps_the_other_direction() {
    let (a, b) = stream_pair();
    UnixSocket::send(&a, b"tail", 0);
    UnixSocket::shutdown(&a, SHUT_WR).unwrap();
    assert_eq!(UnixSocket::send(&a, b"x", 0), SendOutcome::BrokenPipe);
    assert_eq!(read_all(&b, 16), b"tail");
    let mut buffer = [0u8; 4];
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::Eof);
    assert_eq!(UnixSocket::send(&b, b"back", 0), SendOutcome::Sent(4));
    assert_eq!(read_all(&a, 16), b"back");
}

#[test]
fn shutdown_read_ends_local_reads_and_breaks_the_peer_writes() {
    let (a, b) = stream_pair();
    UnixSocket::shutdown(&a, SHUT_RD).unwrap();
    let mut buffer = [0u8; 4];
    assert_eq!(UnixSocket::recv(&a, &mut buffer, 0), RecvOutcome::Eof);
    assert_eq!(UnixSocket::send(&b, b"x", 0), SendOutcome::BrokenPipe);
    assert_eq!(UnixSocket::send(&a, b"ok", 0), SendOutcome::Sent(2));
    assert_eq!(read_all(&b, 4), b"ok");
}

#[test]
fn shutdown_both_directions_and_argument_checks() {
    let (a, b) = stream_pair();
    UnixSocket::shutdown(&a, SHUT_RDWR).unwrap();
    let mut buffer = [0u8; 4];
    assert_eq!(UnixSocket::recv(&a, &mut buffer, 0), RecvOutcome::Eof);
    assert_eq!(UnixSocket::recv(&b, &mut buffer, 0), RecvOutcome::Eof);
    assert_eq!(UnixSocket::send(&a, b"x", 0), SendOutcome::BrokenPipe);
    assert_eq!(UnixSocket::send(&b, b"x", 0), SendOutcome::BrokenPipe);
    assert_eq!(UnixSocket::shutdown(&a, 3), Err(SocketError::BadHow));
    assert_eq!(UnixSocket::shutdown(&a, u32::MAX), Err(SocketError::BadHow));
    UnixSocket::shutdown(&a, SHUT_RD).unwrap();
}

#[test]
fn unconnected_sockets_report_enotconn() {
    let stream = UnixSocket::new(5, SocketType::Stream, false);
    let mut buffer = [0u8; 4];
    assert_eq!(UnixSocket::shutdown(&stream, SHUT_RDWR), Err(SocketError::NotConnected));
    assert_eq!(UnixSocket::send(&stream, b"x", 0), SendOutcome::NotConnected);
    assert_eq!(UnixSocket::recv(&stream, &mut buffer, 0), RecvOutcome::NotConnected);
    assert_eq!(UnixSocket::state(&stream), ConnState::Unconnected);
    assert!(UnixSocket::readable(&stream));
    assert!(UnixSocket::writable(&stream, 1));
    let dgram = UnixSocket::new(6, SocketType::Datagram, true);
    assert!(UnixSocket::nonblock(&dgram));
    assert_eq!(UnixSocket::send(&dgram, b"x", 0), SendOutcome::NotConnected);
    assert_eq!(UnixSocket::recv(&dgram, &mut buffer, 0), RecvOutcome::WouldBlock);
}

#[test]
fn poll_reports_input_output_and_hangup() {
    let (a, b) = stream_pair();
    let all = POLLIN | POLLOUT;
    assert_eq!(UnixSocket::poll_events(&a, all), POLLOUT);
    UnixSocket::send(&b, b"data", 0);
    let events = UnixSocket::poll_events(&a, all);
    assert_ne!(events & POLLIN, 0);
    assert_ne!(events & POLLOUT, 0);
    assert_eq!(events & POLLHUP, 0);
    assert_eq!(UnixSocket::poll_events(&a, POLLOUT) & POLLIN, 0);
    drop(b);
    let events = UnixSocket::poll_events(&a, POLLIN);
    assert_ne!(events & POLLIN, 0);
    assert_ne!(events & POLLHUP, 0);
    assert_ne!(UnixSocket::poll_events(&a, POLLOUT) & POLLOUT, 0);
}

#[test]
fn poll_always_reports_hangup_even_when_not_requested() {
    let (a, b) = stream_pair();
    drop(b);
    assert_ne!(UnixSocket::poll_events(&a, 0) & POLLHUP, 0);
    assert_eq!(UnixSocket::poll_events(&a, 0) & POLLIN, 0);
}

#[test]
fn poll_output_goes_away_while_the_peer_buffer_is_full() {
    let (a, b) = stream_pair();
    assert_ne!(UnixSocket::poll_events(&a, POLLOUT) & POLLOUT, 0);
    let chunk = vec![0u8; STREAM_CAPACITY];
    assert_eq!(UnixSocket::send(&a, &chunk, 0), SendOutcome::Sent(STREAM_CAPACITY));
    assert_eq!(UnixSocket::poll_events(&a, POLLOUT), 0);
    read_all(&b, 1);
    assert_ne!(UnixSocket::poll_events(&a, POLLOUT) & POLLOUT, 0);
}

#[test]
fn poll_after_shutdown_marks_eof_and_hangup() {
    let (a, b) = stream_pair();
    UnixSocket::shutdown(&b, SHUT_WR).unwrap();
    assert_ne!(UnixSocket::poll_events(&a, POLLIN) & POLLIN, 0);
    assert_eq!(UnixSocket::poll_events(&a, POLLIN) & POLLHUP, 0);
    UnixSocket::shutdown(&a, SHUT_RDWR).unwrap();
    assert_ne!(UnixSocket::poll_events(&a, 0) & POLLHUP, 0);
}

#[test]
fn datagram_poll_follows_the_queue() {
    let (a, b) = dgram_pair();
    assert_eq!(UnixSocket::poll_events(&b, POLLIN), 0);
    UnixSocket::send(&a, b"x", 0);
    assert_ne!(UnixSocket::poll_events(&b, POLLIN) & POLLIN, 0);
    read_all(&b, 1);
    assert_eq!(UnixSocket::poll_events(&b, POLLIN), 0);
}

#[test]
fn readable_predicate_matches_what_recv_would_do() {
    let (a, b) = stream_pair();
    assert!(!UnixSocket::readable(&b));
    UnixSocket::send(&a, b"x", 0);
    assert!(UnixSocket::readable(&b));
    read_all(&b, 1);
    assert!(!UnixSocket::readable(&b));
    UnixSocket::shutdown(&b, SHUT_RD).unwrap();
    assert!(UnixSocket::readable(&b));
}

static EVENTS: Mutex<Vec<(usize, &'static str)>> = Mutex::new(Vec::new());

fn record_wake(id: usize, direction: PipeDirection) {
    if id >= 10_000 {
        let side = match direction {
            PipeDirection::Read => "read",
            PipeDirection::Write => "write",
        };
        EVENTS.lock().unwrap().push((id, side));
    }
}

fn record_release(id: usize) {
    if id >= 10_000 {
        EVENTS.lock().unwrap().push((id, "release"));
    }
}

#[test]
fn wakeups_and_releases_reach_the_scheduler_hooks() {
    set_hooks(record_wake, record_release);
    EVENTS.lock().unwrap().clear();
    let (a, b) = UnixSocket::pair(SocketType::Stream, 10_001, 10_002, false);
    UnixSocket::send(&a, b"x", 0);
    assert!(EVENTS.lock().unwrap().contains(&(10_002, "read")));
    read_all(&b, 1);
    assert!(EVENTS.lock().unwrap().contains(&(10_001, "write")));
    EVENTS.lock().unwrap().clear();
    UnixSocket::shutdown(&a, SHUT_WR).unwrap();
    let events = EVENTS.lock().unwrap().clone();
    assert!(events.contains(&(10_002, "read")));
    assert!(events.contains(&(10_001, "write")));
    EVENTS.lock().unwrap().clear();
    drop(a);
    let events = EVENTS.lock().unwrap().clone();
    assert!(events.contains(&(10_002, "read")));
    assert!(events.contains(&(10_002, "write")));
    assert!(events.contains(&(10_001, "release")));
    assert!(!events.contains(&(10_002, "release")));
    EVENTS.lock().unwrap().clear();
    drop(b);
    assert!(EVENTS.lock().unwrap().contains(&(10_002, "release")));
}
