//! Fixed user virtual address layout and range validation.
//!
//! The user half currently uses a single PML4 slot: a 64 KiB program window,
//! a sigreturn trampoline page one MiB above it, and a 16 KiB stack below
//! `0x0000_0080_0020_0000`. Anonymous `mmap` allocations grow top-down in the
//! gap between the program window and the trampoline page.
//!
//! [`range_valid`] describes this fixed layout. Processes validate syscall
//! buffers against their [`crate::mm::vma::VmMap`] first (see
//! `scheduler::current_user_allows`), so the fixed helpers remain the layout
//! contract and the fallback used without a current process.

use super::vma::{VmAccess, VmMap};

pub const PROGRAM_BASE: usize = 0x0000_0080_0000_0000;
pub const PROGRAM_PAGES: usize = 16;
pub const PROGRAM_SIZE: usize = PROGRAM_PAGES * 4096;

/// Kernel-provided `rt_sigreturn` trampoline.
///
/// `binfmt_elf::build_image` maps this page read-only/executable into every
/// user address space. Fork inherits it through the normal user-mapping clone;
/// execve recreates it because it builds a fresh address space.
pub const TRAMPOLINE_BASE: usize = 0x0000_0080_0010_0000;
pub const TRAMPOLINE_PAGES: usize = 1;
pub const TRAMPOLINE_SIZE: usize = TRAMPOLINE_PAGES * 4096;
pub const TRAMPOLINE_END: usize = TRAMPOLINE_BASE + TRAMPOLINE_SIZE;

pub const STACK_TOP: usize = 0x0000_0080_0020_0000;
pub const STACK_PAGES: usize = 4;
pub const STACK_SIZE: usize = STACK_PAGES * 4096;
pub const STACK_BASE: usize = STACK_TOP - STACK_SIZE;

/// Arena for top-down anonymous mappings.
///
/// The ceiling leaves one guard page below the trampoline, so a mapping never
/// runs into the page the kernel needs for `rt_sigreturn`. The floor is the
/// fixed heap start; the live heap VMA keeps growth collisions in check.
pub const MMAP_TOP: usize = TRAMPOLINE_BASE - 4096;
pub const MMAP_BOTTOM: usize = PROGRAM_BASE + PROGRAM_SIZE;

/// Whether `[start, end)` intersects the kernel trampoline page.
pub const fn overlaps_trampoline(start: usize, end: usize) -> bool {
    start < TRAMPOLINE_END && TRAMPOLINE_BASE < end
}

/// Whether `[start, end)` intersects the fixed user stack.
///
/// The stack is unmappable by `mmap`/`munmap`/`mprotect`: signal delivery
/// writes `SignalFrame` directly to it from kernel mode, so a missing or
/// read-only stack page would fault in ring 0.
pub const fn overlaps_stack(start: usize, end: usize) -> bool {
    start < STACK_TOP && STACK_BASE < end
}

/// Validates the address of a `MAP_FIXED` mapping.
///
/// The range must be page aligned, live entirely inside the user PML4 slot
/// (which excludes the null page and anything below [`PROGRAM_BASE`]), and may
/// never replace the trampoline or the kernel-managed stack.
pub fn fixed_mapping_valid(address: usize, length: usize) -> bool {
    if length == 0 || address % 4096 != 0 {
        return false;
    }
    let Some(end) = address.checked_add(length) else {
        return false;
    };
    address >= PROGRAM_BASE
        && end <= USER_TOP
        && !overlaps_trampoline(address, end)
        && !overlaps_stack(address, end)
}

pub fn program_valid(address: usize, length: usize) -> bool {
    let Some(end) = address.checked_add(length) else {
        return false;
    };
    address >= PROGRAM_BASE && end <= PROGRAM_BASE + PROGRAM_SIZE
}

pub fn trampoline_valid(address: usize, length: usize) -> bool {
    let Some(end) = address.checked_add(length) else {
        return false;
    };
    address >= TRAMPOLINE_BASE && end <= TRAMPOLINE_END
}

pub fn stack_valid(address: usize, length: usize) -> bool {
    let Some(end) = address.checked_add(length) else {
        return false;
    };
    address >= STACK_BASE && end <= STACK_TOP
}

/// User buffers may only name the program data window or the stack; the
/// trampoline is executable by ring 3 but is never a syscall buffer.
pub fn range_valid(address: usize, length: usize) -> bool {
    program_valid(address, length) || stack_valid(address, length)
}

/// Whether `[address, address + length)` may be read through `map`.
///
/// Unlike [`range_valid`], this follows the live VMA set, so buffers on the
/// `brk` heap or in an anonymous `mmap` are accepted while genuinely
/// unmapped holes are not. A zero-length range is trivially allowed.
pub fn readable(map: &VmMap, address: usize, length: usize) -> bool {
    map.allows(address, length, VmAccess::Read)
}

/// Whether `[address, address + length)` may be written through `map`.
pub fn writable(map: &VmMap, address: usize, length: usize) -> bool {
    map.allows(address, length, VmAccess::Write)
}

/// Whether `[address, address + length)` may be executed through `map`.
pub fn executable(map: &VmMap, address: usize, length: usize) -> bool {
    map.allows(address, length, VmAccess::Execute)
}

pub const PML4_SHIFT: usize = 39;
pub const USER_PML4_INDEX: usize = 1;

/// First address past the user half (the single PML4 slot in use).
pub const USER_TOP: usize = (USER_PML4_INDEX + 1) << PML4_SHIFT;

pub const fn pml4_index(address: usize) -> usize {
    address >> PML4_SHIFT
}

const _: () = assert!(PROGRAM_BASE == USER_PML4_INDEX << PML4_SHIFT);
const _: () = assert!(pml4_index(PROGRAM_BASE) == USER_PML4_INDEX);
const _: () = assert!(pml4_index(USER_TOP - 1) == USER_PML4_INDEX);
const _: () = assert!(MMAP_BOTTOM < MMAP_TOP);
const _: () = assert!(MMAP_TOP + 4096 == TRAMPOLINE_BASE);
const _: () = assert!(pml4_index(TRAMPOLINE_BASE) == USER_PML4_INDEX);
const _: () = assert!(pml4_index(STACK_TOP - 1) == USER_PML4_INDEX);
const _: () = assert!(TRAMPOLINE_SIZE == 4096);
const _: () = assert!(TRAMPOLINE_BASE >= PROGRAM_BASE + PROGRAM_SIZE);
const _: () = assert!(TRAMPOLINE_END <= STACK_BASE);
