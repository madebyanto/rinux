//! Address-space lifecycle coverage for Phase A step A3.
//!
//! These tests drive the same primitives the scheduler uses for `fork`,
//! `execve` and exit: demand-filled leaves becoming copy-on-write, read-only
//! mappings shared by `fork`, `PROT_NONE` holes, image replacement and early
//! release of the user tree when a process becomes a zombie.

use hosttest::address_space::{AddressSpace, CowError};
use hosttest::frame::{FrameError, FRAME_SIZE};
use hosttest::pte::{CowLeafError, NO_EXECUTE, USER, WRITABLE};

const V0: usize = 0x0000_0080_0000_0000;
const V1: usize = V0 + 0x1000;
const V2: usize = V0 + 0x2000;

fn map_rw(space: &mut AddressSpace, virt: usize) -> usize {
    space
        .map_zeroed_user(virt, USER | WRITABLE | NO_EXECUTE)
        .expect("map writable user page");
    hosttest::paging::translate_in(space.root(), virt).expect("mapped page")
}

fn fill_frame(address: usize, byte: u8) {
    unsafe { core::ptr::write_bytes(address as *mut u8, byte, FRAME_SIZE) };
}

fn frame_byte(address: usize, offset: usize) -> u8 {
    unsafe { core::ptr::read_volatile((address + offset) as *const u8) }
}

#[test]
fn demand_faulted_pages_fork_copy_on_write_and_release_every_frame() {
    let _serial = hosttest::lock_page_table_tests();
    hosttest::init_frames();
    hosttest::paging::init_kernel_root();
    let baseline = hosttest::free_frame_count();

    // `map_zeroed_user` is the page the demand-fault path installs.
    let mut parent = AddressSpace::new().expect("parent address space");
    let p0 = map_rw(&mut parent, V0);
    let p1 = map_rw(&mut parent, V1);
    fill_frame(p0, 0x11);
    fill_frame(p1, 0x22);

    let mut child = parent.clone_user().expect("child clone");
    assert_eq!(hosttest::frame_refcount(p0), Ok(2));
    assert_eq!(hosttest::frame_refcount(p1), Ok(2));

    // Both parents and children were left read-only/COW, so either side can
    // enter the COW path. The child gets a private copy.
    child.handle_cow_fault(V0).expect("child COW fault");
    let child_p0 = hosttest::paging::translate_in(child.root(), V0).expect("child page");
    assert_ne!(child_p0, p0);
    assert_eq!(hosttest::frame_refcount(p0), Ok(1));
    assert_eq!(hosttest::frame_refcount(child_p0), Ok(1));
    assert_eq!(frame_byte(child_p0, 0), 0x11);

    // The parent is now the sole owner of the old frame, so it is promoted in
    // place instead of copied.
    let free_before = hosttest::free_frame_count();
    parent.handle_cow_fault(V0).expect("parent COW fault");
    assert_eq!(
        hosttest::paging::translate_in(parent.root(), V0),
        Some(p0)
    );
    assert_eq!(hosttest::free_frame_count(), free_before);

    // Writes through the parent must not reach the child's private copy.
    fill_frame(p0, 0x33);
    assert_eq!(frame_byte(child_p0, 0), 0x11);
    assert_eq!(frame_byte(p0, 0), 0x33);

    // V1 stayed shared and COW. Dropping the child leaves a lone reference,
    // which the parent can promote without allocating another frame.
    drop(child);
    assert_eq!(hosttest::frame_refcount(p1), Ok(1));
    parent.handle_cow_fault(V1).expect("promote sole owner");
    assert_eq!(
        hosttest::paging::translate_in(parent.root(), V1),
        Some(p1)
    );
    assert_eq!(frame_byte(p1, 0), 0x22);
    drop(parent);

    assert_eq!(hosttest::free_frame_count(), baseline);
}

#[test]
fn read_only_pages_shared_by_fork_are_reprotected_as_cow() {
    let _serial = hosttest::lock_page_table_tests();
    hosttest::init_frames();
    hosttest::paging::init_kernel_root();
    let baseline = hosttest::free_frame_count();

    let mut parent = AddressSpace::new().expect("parent address space");
    let original = map_rw(&mut parent, V0);
    fill_frame(original, 0x5A);
    assert!(parent.protect_user(V0, false, false));

    let mut child = parent.clone_user().expect("child clone");
    assert_eq!(hosttest::frame_refcount(original), Ok(2));
    // A page that was already read-only at fork is shared by reference, not
    // marked COW: a write still has to be rejected as a protection fault.
    assert_eq!(
        child.handle_cow_fault(V0),
        Err(CowError::Leaf(CowLeafError::NotCow))
    );
    assert_eq!(hosttest::frame_refcount(original), Ok(2));

    // Re-protecting it writable must not hand the child the parent's frame.
    // The shared leaf becomes COW, and the next write copies it.
    assert!(child.protect_user(V0, true, false));
    child.handle_cow_fault(V0).expect("COW after mprotect");
    let child_page = hosttest::paging::translate_in(child.root(), V0).expect("child page");
    assert_ne!(child_page, original);
    assert_eq!(hosttest::frame_refcount(original), Ok(1));
    assert_eq!(hosttest::frame_refcount(child_page), Ok(1));
    assert_eq!(frame_byte(child_page, 0), 0x5A);

    fill_frame(child_page, 0x77);
    assert_eq!(frame_byte(original, 0), 0x5A);
    assert_eq!(
        hosttest::paging::translate_in(parent.root(), V0),
        Some(original)
    );

    drop(child);
    assert_eq!(hosttest::frame_refcount(original), Ok(1));
    drop(parent);

    assert_eq!(hosttest::free_frame_count(), baseline);
}

#[test]
fn prot_none_pages_are_absent_across_fork_and_release_frames() {
    let _serial = hosttest::lock_page_table_tests();
    hosttest::init_frames();
    hosttest::paging::init_kernel_root();
    let baseline = hosttest::free_frame_count();

    let mut parent = AddressSpace::new().expect("parent address space");
    let removed = map_rw(&mut parent, V0);
    let kept = map_rw(&mut parent, V1);

    // `Process::mprotect(PROT_NONE)` represents the range with absent PTEs.
    parent.unmap_user(V0).expect("unmap PROT_NONE page");
    assert_eq!(hosttest::paging::translate_in(parent.root(), V0), None);
    assert_eq!(
        hosttest::frame_refcount(removed),
        Err(FrameError::NotAllocated)
    );

    let child = parent.clone_user().expect("child clone");
    assert_eq!(hosttest::paging::translate_in(child.root(), V0), None);
    assert_eq!(
        hosttest::paging::translate_in(child.root(), V1),
        Some(kept)
    );
    assert_eq!(hosttest::frame_refcount(kept), Ok(2));

    drop(child);
    assert_eq!(hosttest::frame_refcount(kept), Ok(1));

    // A later access or mprotect demand-fills a fresh zero page instead of
    // resurrecting the released frame.
    parent
        .map_zeroed_user(V0, USER | WRITABLE | NO_EXECUTE)
        .expect("demand-fill after PROT_NONE");
    let fresh = hosttest::paging::translate_in(parent.root(), V0).expect("fresh page");
    assert_ne!(fresh, removed);
    assert_eq!(frame_byte(fresh, 0), 0);
    drop(parent);

    assert_eq!(hosttest::free_frame_count(), baseline);
}

#[test]
fn exec_style_image_replacement_releases_the_old_address_space() {
    let _serial = hosttest::lock_page_table_tests();
    hosttest::init_frames();
    hosttest::paging::init_kernel_root();
    let baseline = hosttest::free_frame_count();

    let mut parent = AddressSpace::new().expect("parent address space");
    let shared = map_rw(&mut parent, V0);
    fill_frame(shared, 0x42);
    let mut child = parent.clone_user().expect("child clone");
    assert_eq!(hosttest::frame_refcount(shared), Ok(2));

    // `execve` builds a complete replacement image, then drops the old space.
    let mut image = AddressSpace::new().expect("exec image");
    let private = map_rw(&mut image, V0);
    fill_frame(private, 0x99);
    assert_ne!(private, shared);

    let old = core::mem::replace(&mut child, image);
    drop(old);

    // The child's reference to the old COW page is gone; the parent survives.
    assert_eq!(hosttest::frame_refcount(shared), Ok(1));
    assert_eq!(
        hosttest::paging::translate_in(parent.root(), V0),
        Some(shared)
    );
    assert_eq!(
        hosttest::paging::translate_in(child.root(), V0),
        Some(private)
    );

    // With one reference left, the parent promotes its COW leaf in place.
    parent.handle_cow_fault(V0).expect("promote after exec");
    assert_eq!(
        hosttest::paging::translate_in(parent.root(), V0),
        Some(shared)
    );
    assert_eq!(frame_byte(shared, 0), 0x42);
    assert_eq!(frame_byte(private, 0), 0x99);

    drop(parent);
    drop(child);
    assert_eq!(hosttest::free_frame_count(), baseline);
}

#[test]
fn exit_release_frees_user_frames_and_leaves_the_root_usable() {
    let _serial = hosttest::lock_page_table_tests();
    hosttest::init_frames();
    hosttest::paging::init_kernel_root();
    let baseline = hosttest::free_frame_count();

    let mut space = AddressSpace::new().expect("process address space");
    let p0 = map_rw(&mut space, V0);
    let p1 = map_rw(&mut space, V1);
    let root = space.root();
    // A forked sibling keeps COW references to both frames.
    let sibling = space.clone_user().expect("sibling clone");
    assert_eq!(hosttest::frame_refcount(p0), Ok(2));
    assert_eq!(hosttest::frame_refcount(p1), Ok(2));

    // Exiting runs on the process root, so the release path must swap CR3
    // before it starts freeing the tables the CPU still points at.
    hosttest::arch::x86_64::cpu::write_cr3(root);
    space.release_user_mappings();
    assert_eq!(
        hosttest::paging::active_root(),
        hosttest::paging::kernel_root()
    );
    assert_eq!(hosttest::paging::translate_in(space.root(), V0), None);
    assert_eq!(hosttest::paging::translate_in(space.root(), V1), None);
    assert_eq!(hosttest::frame_refcount(p0), Ok(1));
    assert_eq!(hosttest::frame_refcount(p1), Ok(1));

    // Idempotent, and the root stays valid for a later image installation.
    space.release_user_mappings();
    let fresh = map_rw(&mut space, V0);
    assert_eq!(
        hosttest::paging::translate_in(space.root(), V0),
        Some(fresh)
    );

    drop(sibling);
    drop(space);
    assert_eq!(hosttest::free_frame_count(), baseline);
}

#[test]
fn fork_flushes_the_tlb_for_every_rewritten_parent_leaf() {
    let _serial = hosttest::lock_page_table_tests();
    hosttest::init_frames();
    hosttest::paging::init_kernel_root();
    let baseline = hosttest::free_frame_count();

    let mut parent = AddressSpace::new().expect("parent address space");
    let p0 = map_rw(&mut parent, V0);
    let p1 = map_rw(&mut parent, V1);
    let readonly = map_rw(&mut parent, V2);
    assert!(parent.protect_user(V2, false, false));

    // `fork` rewrites writable parent leaves to COW while the parent root is
    // active; each rewrite must invalidate the cached translation.
    hosttest::arch::x86_64::cpu::write_cr3(parent.root());
    hosttest::arch::x86_64::cpu::reset_invlpg_count();
    let child = parent.clone_user().expect("child clone");
    assert_eq!(hosttest::arch::x86_64::cpu::invlpg_count(), 2);

    assert_eq!(hosttest::frame_refcount(p0), Ok(2));
    assert_eq!(hosttest::frame_refcount(p1), Ok(2));
    // The read-only leaf is shared by reference and needs no invalidation.
    assert_eq!(hosttest::frame_refcount(readonly), Ok(2));

    drop(child);
    drop(parent);
    assert_eq!(hosttest::free_frame_count(), baseline);
}
