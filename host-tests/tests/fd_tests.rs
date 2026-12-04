use hosttest::fs::fd::{
    FdEntry, FdError, FdTable, FileDescription, FD_CLOEXEC, MAX_FDS,
};
use hosttest::fs::vfs::{File, O_ACCMODE, O_APPEND, O_CLOEXEC, O_CREAT, O_NONBLOCK, O_RDWR, O_TRUNC};

fn file(table: &FdTable, fd: u32) -> File {
    match table.entry(fd).unwrap() {
        FdEntry::File(file) => file.snapshot(),
        other => panic!("descriptor {} is not a file: {:?}", fd, other),
    }
}

fn description(table: &FdTable, fd: u32) -> std::sync::Arc<FileDescription> {
    match table.entry(fd).unwrap() {
        FdEntry::File(file) => file,
        other => panic!("descriptor {} is not a file: {:?}", fd, other),
    }
}

#[test]
fn initializes_standard_file_descriptors() {
    let table = FdTable::new();
    assert_eq!(table.entry(0).unwrap(), FdEntry::Keyboard);
    assert_eq!(table.entry(1).unwrap(), FdEntry::Console);
    assert_eq!(table.entry(2).unwrap(), FdEntry::Console);
    assert_eq!(table.entry(3), Err(FdError::InvalidFd));
}

#[test]
fn allocates_lowest_free_file_descriptor_and_reuses_closed() {
    let mut table = FdTable::new();
    assert_eq!(table.open_file(2, 0), Ok(3));
    assert_eq!(table.open_file(5, 0), Ok(4));
    assert_eq!(
        file(&table, 3),
        File {
            node: 2,
            offset: 0,
            flags: 0
        }
    );
    table.close(3).unwrap();
    assert_eq!(table.open_file(9, 0), Ok(3));
    assert_eq!(
        file(&table, 4),
        File {
            node: 5,
            offset: 0,
            flags: 0
        }
    );
}

#[test]
fn preserves_open_flags_on_file_descriptors() {
    let mut table = FdTable::new();
    let fd = table.open_file(8, 0o2001).unwrap();
    assert_eq!(
        file(&table, fd),
        File {
            node: 8,
            offset: 0,
            flags: 0o2001
        }
    );
}

#[test]
fn strips_o_cloexec_from_the_shared_description() {
    let mut table = FdTable::new();
    let fd = table.open_file(8, O_RDWR | O_CLOEXEC).unwrap();
    assert_eq!(table.fd_flags(fd), Ok(FD_CLOEXEC));
    assert_eq!(file(&table, fd).flags & O_CLOEXEC, 0);
    assert_eq!(file(&table, fd).flags & O_ACCMODE, O_RDWR);
}

#[test]
fn updates_offsets_and_rejects_invalid_descriptors() {
    let mut table = FdTable::new();
    assert_eq!(table.set_offset(0, 10), Err(FdError::InvalidFd));
    assert_eq!(table.close(0), Err(FdError::InvalidFd));
    assert_eq!(table.close(MAX_FDS as u32), Err(FdError::InvalidFd));
    let fd = table.open_file(7, 0).unwrap();
    table.set_offset(fd, 42).unwrap();
    assert_eq!(
        file(&table, fd),
        File {
            node: 7,
            offset: 42,
            flags: 0
        }
    );
    assert!(table.close(fd).is_ok());
    assert_eq!(table.entry(fd), Err(FdError::InvalidFd));
}

#[test]
fn reports_no_free_descriptor() {
    let mut table = FdTable::new();
    for _ in 3..MAX_FDS {
        table.open_file(2, 0).unwrap();
    }
    assert_eq!(table.open_file(2, 0), Err(FdError::NoFreeFd));
    table.close(3).unwrap();
    assert_eq!(table.open_file(2, 0), Ok(3));
}

#[test]
fn duplicate_lowest_shares_one_open_file_description() {
    let mut table = FdTable::new();
    let first = table.open_file(7, O_RDWR).unwrap();
    let outcome = table.duplicate_lowest(first, 0, 0).unwrap();
    let second = outcome.fd;
    assert_eq!(second, 4);
    assert!(outcome.replaced.is_none());

    // Both descriptors point at the same description, so a position change
    // through one is visible through the other.
    assert_eq!(table.entry(first).unwrap(), table.entry(second).unwrap());
    table.set_offset(first, 99).unwrap();
    assert_eq!(file(&table, second).offset, 99);
}

#[test]
fn duplicate_lowest_honours_the_minimum_and_cloexec() {
    let mut table = FdTable::new();
    let fd = table.open_file(7, 0).unwrap();
    let outcome = table.duplicate_lowest(fd, 8, FD_CLOEXEC).unwrap();
    assert_eq!(outcome.fd, 8);
    assert_eq!(table.fd_flags(8), Ok(FD_CLOEXEC));
    assert_eq!(table.fd_flags(fd), Ok(0));

    // `min` past the table cannot allocate.
    assert!(matches!(
        table.duplicate_lowest(fd, MAX_FDS as u32, 0),
        Err(FdError::NoFreeFd)
    ));
    assert!(matches!(
        table.duplicate_lowest(MAX_FDS as u32, 0, 0),
        Err(FdError::InvalidFd)
    ));
}

#[test]
fn duplicate_to_replaces_the_destination_and_returns_it() {
    let mut table = FdTable::new();
    let source = table.open_file(1, O_RDWR).unwrap();
    let target = table.open_file(2, O_RDWR).unwrap();
    table.set_fd_flags(target, FD_CLOEXEC).unwrap();

    let outcome = table.duplicate_to(source, target, 0).unwrap();
    assert_eq!(outcome.fd, target);
    assert_eq!(outcome.node, Some(1));
    let replaced = outcome.replaced.expect("destination was open");
    assert_eq!(replaced.node(), Some(2));

    // The destination now shares the source description and the explicit
    // per-descriptor flags passed to `duplicate_to` (here: no CLOEXEC).
    assert_eq!(table.entry(source).unwrap(), table.entry(target).unwrap());
    assert_eq!(table.fd_flags(target), Ok(0));
}

#[test]
fn duplicate_to_equal_descriptor_is_a_noop() {
    let mut table = FdTable::new();
    let fd = table.open_file(7, 0).unwrap();
    table.set_fd_flags(fd, FD_CLOEXEC).unwrap();

    let outcome = table.duplicate_to(fd, fd, 0).unwrap();
    assert_eq!(outcome.fd, fd);
    assert!(outcome.node.is_none());
    assert!(outcome.replaced.is_none());
    // `dup2(fd, fd)` must not clear close-on-exec.
    assert_eq!(table.fd_flags(fd), Ok(FD_CLOEXEC));

    assert!(matches!(
        table.duplicate_to(fd, MAX_FDS as u32, 0),
        Err(FdError::InvalidFd)
    ));
}

#[test]
fn reads_and_writes_per_descriptor_flags() {
    let mut table = FdTable::new();
    let fd = table.open_file(7, 0).unwrap();
    assert_eq!(table.fd_flags(fd), Ok(0));
    table.set_fd_flags(fd, FD_CLOEXEC | 0x10).unwrap();
    // Only FD_CLOEXEC is defined; unknown bits are ignored.
    assert_eq!(table.fd_flags(fd), Ok(FD_CLOEXEC));
    assert_eq!(table.fd_flags(0), Ok(0));
    assert_eq!(
        table.set_fd_flags(MAX_FDS as u32, FD_CLOEXEC),
        Err(FdError::InvalidFd)
    );
}

#[test]
fn status_flags_are_shared_but_preserve_access_and_creation_flags() {
    let mut table = FdTable::new();
    let first = table
        .open_file(7, O_RDWR | O_CREAT | O_TRUNC | O_NONBLOCK)
        .unwrap();
    let second = table.duplicate_lowest(first, 0, 0).unwrap().fd;

    let shared = description(&table, first);
    shared.update_status_flags(O_APPEND);
    let flags = shared.flags();
    assert_eq!(flags & O_ACCMODE, O_RDWR);
    assert_eq!(flags & O_CREAT, O_CREAT);
    assert_eq!(flags & O_TRUNC, O_TRUNC);
    assert_eq!(flags & O_APPEND, O_APPEND);
    assert_eq!(flags & O_NONBLOCK, 0);
    assert_eq!(file(&table, second).flags, flags);
}

#[test]
fn close_on_exec_removes_only_flagged_descriptors() {
    let mut table = FdTable::new();
    let flagged = table.open_file(1, O_CLOEXEC).unwrap();
    let also_flagged = table.open_file(2, 0).unwrap();
    let kept = table.open_file(3, 0).unwrap();
    table.set_fd_flags(also_flagged, FD_CLOEXEC).unwrap();

    let removed = table.take_cloexec();
    assert_eq!(removed.len(), 2);
    assert_eq!(table.entry(flagged), Err(FdError::InvalidFd));
    assert_eq!(table.entry(also_flagged), Err(FdError::InvalidFd));
    assert!(table.entry(kept).is_ok());
    // Standard descriptors without FD_CLOEXEC survive exec.
    assert!(table.entry(1).is_ok());

    // A second exec has nothing left to close.
    assert!(table.take_cloexec().is_empty());
}
