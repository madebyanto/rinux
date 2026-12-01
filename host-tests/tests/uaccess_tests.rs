use hosttest::uaccess::{
    executable, fixed_mapping_valid, pml4_index, range_valid, readable, stack_valid,
    trampoline_valid, writable, MMAP_BOTTOM, MMAP_TOP, PROGRAM_BASE, PROGRAM_SIZE, STACK_BASE,
    STACK_TOP, TRAMPOLINE_BASE, TRAMPOLINE_END, TRAMPOLINE_SIZE, USER_PML4_INDEX, USER_TOP,
};
use hosttest::vma::{
    VmMap, MAP_ANONYMOUS, MAP_PRIVATE, PAGE_SIZE, PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE,
};

#[test]
fn accepts_the_user_program_and_stack_ranges() {
    assert!(range_valid(PROGRAM_BASE, 1));
    assert!(range_valid(PROGRAM_BASE, PROGRAM_SIZE));
    assert!(range_valid(PROGRAM_BASE + 16, 32));
    assert!(range_valid(STACK_BASE, 1));
    assert!(range_valid(STACK_TOP - 1, 1));
    assert!(range_valid(STACK_TOP - 16, 16));
}

#[test]
fn stack_valid_rejects_program_and_kernel_addresses() {
    assert!(stack_valid(STACK_BASE, 1));
    assert!(stack_valid(STACK_TOP - 16, 16));
    assert!(!stack_valid(PROGRAM_BASE, 1));
    assert!(!stack_valid(STACK_BASE - 1, 1));
    assert!(!stack_valid(STACK_TOP, 1));
}

#[test]
fn rejects_kernel_and_unmapped_addresses() {
    assert!(!range_valid(0, 8));
    assert!(!range_valid(0x10_0000, 8));
    assert!(!range_valid(PROGRAM_BASE - 1, 1));
    assert!(!range_valid(PROGRAM_BASE + PROGRAM_SIZE, 1));
    assert!(!range_valid(STACK_BASE - 1, 1));
    assert!(!range_valid(STACK_TOP, 1));
}

#[test]
fn rejects_ranges_that_cross_a_boundary_or_overflow() {
    assert!(!range_valid(PROGRAM_BASE + PROGRAM_SIZE - 1, 2));
    assert!(!range_valid(STACK_TOP - 1, 2));
    assert!(!range_valid(usize::MAX, 2));
    assert!(!range_valid(usize::MAX - 1, 2));
}

#[test]
fn user_ranges_live_in_a_single_pml4_slot() {
    assert_eq!(USER_PML4_INDEX, 1);
    assert_eq!(pml4_index(PROGRAM_BASE), USER_PML4_INDEX);
    assert_eq!(pml4_index(STACK_BASE), USER_PML4_INDEX);
    assert_eq!(pml4_index(STACK_TOP - 1), USER_PML4_INDEX);
    assert_eq!(pml4_index(TRAMPOLINE_BASE), USER_PML4_INDEX);
    assert_eq!(pml4_index(0), 0);
    assert_eq!(pml4_index(0x4444_0000_0000), 136);
}

#[test]
fn trampoline_page_sits_between_the_program_and_the_stack() {
    assert_eq!(TRAMPOLINE_BASE, 0x0000_0080_0010_0000);
    assert_eq!(TRAMPOLINE_BASE % 4096, 0);
    assert_eq!(TRAMPOLINE_SIZE, 4096);
    assert_eq!(TRAMPOLINE_END, TRAMPOLINE_BASE + TRAMPOLINE_SIZE);
    assert!(TRAMPOLINE_BASE >= PROGRAM_BASE + PROGRAM_SIZE);
    assert!(TRAMPOLINE_END <= STACK_BASE);

    assert!(trampoline_valid(TRAMPOLINE_BASE, 1));
    assert!(trampoline_valid(TRAMPOLINE_BASE, TRAMPOLINE_SIZE));
    assert!(!trampoline_valid(TRAMPOLINE_BASE, TRAMPOLINE_SIZE + 1));
    assert!(!trampoline_valid(TRAMPOLINE_BASE - 1, 1));
    assert!(!trampoline_valid(TRAMPOLINE_END, 1));

    // The trampoline is executable by ring 3, never a syscall buffer.
    assert!(!range_valid(TRAMPOLINE_BASE, 1));
}

#[test]
fn fixed_mappings_stay_inside_the_user_half_and_off_the_trampoline() {
    assert!(fixed_mapping_valid(PROGRAM_BASE, PAGE_SIZE));
    assert!(fixed_mapping_valid(MMAP_BOTTOM, PAGE_SIZE));
    assert!(fixed_mapping_valid(MMAP_TOP, PAGE_SIZE));
    assert!(fixed_mapping_valid(TRAMPOLINE_END, PAGE_SIZE));
    assert!(fixed_mapping_valid(USER_TOP - PAGE_SIZE, PAGE_SIZE));

    // The null page and the kernel half are out of bounds.
    assert!(!fixed_mapping_valid(0, PAGE_SIZE));
    assert!(!fixed_mapping_valid(PROGRAM_BASE - PAGE_SIZE, PAGE_SIZE));
    assert!(!fixed_mapping_valid(USER_TOP - PAGE_SIZE, 2 * PAGE_SIZE));
    // Misaligned bases and empty lengths are invalid.
    assert!(!fixed_mapping_valid(PROGRAM_BASE + 1, PAGE_SIZE));
    assert!(!fixed_mapping_valid(PROGRAM_BASE, 0));
    // The sigreturn trampoline and the fixed stack may never be replaced.
    assert!(!fixed_mapping_valid(TRAMPOLINE_BASE, PAGE_SIZE));
    assert!(!fixed_mapping_valid(TRAMPOLINE_BASE - PAGE_SIZE, 2 * PAGE_SIZE));
    assert!(!fixed_mapping_valid(TRAMPOLINE_END - PAGE_SIZE, 2 * PAGE_SIZE));
    assert!(!fixed_mapping_valid(STACK_BASE, STACK_TOP - STACK_BASE));
    assert!(!fixed_mapping_valid(STACK_BASE - PAGE_SIZE, 2 * PAGE_SIZE));
    assert!(!fixed_mapping_valid(STACK_TOP - PAGE_SIZE, 2 * PAGE_SIZE));
}

#[test]
fn mmap_arena_sits_between_the_program_window_and_the_trampoline() {
    assert_eq!(MMAP_BOTTOM, PROGRAM_BASE + PROGRAM_SIZE);
    assert_eq!(MMAP_TOP + PAGE_SIZE, TRAMPOLINE_BASE);
    assert!(MMAP_BOTTOM < MMAP_TOP);
    assert!(!range_valid(MMAP_TOP, 1));
}

fn buffer_map() -> VmMap {
    let mut map = VmMap::new();
    // A program segment, a lazily grown heap page, the trampoline and stack.
    map.insert_range(
        PROGRAM_BASE,
        PROGRAM_BASE + PROGRAM_SIZE,
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE,
    )
    .unwrap();
    map.insert_range(
        MMAP_BOTTOM,
        MMAP_BOTTOM + PAGE_SIZE,
        PROT_READ | PROT_WRITE | PROT_EXEC,
        MAP_PRIVATE | MAP_ANONYMOUS,
    )
    .unwrap();
    map.insert_range(
        TRAMPOLINE_BASE,
        TRAMPOLINE_END,
        PROT_READ | PROT_EXEC,
        MAP_PRIVATE,
    )
    .unwrap();
    map.insert_range(
        STACK_BASE,
        STACK_TOP,
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE,
    )
    .unwrap();
    map
}

#[test]
fn vma_aware_buffer_checks_follow_the_live_map() {
    let map = buffer_map();

    assert!(readable(&map, PROGRAM_BASE, PROGRAM_SIZE));
    assert!(writable(&map, PROGRAM_BASE, PROGRAM_SIZE));
    assert!(readable(&map, MMAP_BOTTOM, PAGE_SIZE));
    assert!(writable(&map, MMAP_BOTTOM, PAGE_SIZE));
    assert!(executable(&map, MMAP_BOTTOM, PAGE_SIZE));
    assert!(writable(&map, STACK_TOP - PAGE_SIZE, PAGE_SIZE));
    assert!(readable(&map, STACK_TOP - PAGE_SIZE, PAGE_SIZE));

    // The trampoline is readable and executable, but never writable.
    assert!(executable(&map, TRAMPOLINE_BASE, 1));
    assert!(readable(&map, TRAMPOLINE_BASE, 1));
    assert!(!writable(&map, TRAMPOLINE_BASE, 1));

    // Unmapped holes and ranges crossing a gap are rejected.
    assert!(!readable(&map, TRAMPOLINE_END, 1));
    assert!(!readable(&map, MMAP_BOTTOM + PAGE_SIZE, 1));
    assert!(!writable(&map, MMAP_BOTTOM + PAGE_SIZE, 1));
    assert!(!readable(&map, TRAMPOLINE_END - 1, 2));
}

#[test]
fn vma_aware_checks_respect_protection() {
    let mut map = VmMap::new();
    map.insert_range(MMAP_BOTTOM, MMAP_BOTTOM + PAGE_SIZE, PROT_READ, MAP_PRIVATE)
        .unwrap();
    map.insert_range(
        MMAP_BOTTOM + PAGE_SIZE,
        MMAP_BOTTOM + 2 * PAGE_SIZE,
        PROT_NONE,
        MAP_PRIVATE,
    )
    .unwrap();

    assert!(readable(&map, MMAP_BOTTOM, PAGE_SIZE));
    assert!(!writable(&map, MMAP_BOTTOM, PAGE_SIZE));
    assert!(!executable(&map, MMAP_BOTTOM, PAGE_SIZE));
    assert!(!readable(&map, MMAP_BOTTOM + PAGE_SIZE, PAGE_SIZE));
    assert!(!writable(&map, MMAP_BOTTOM + PAGE_SIZE, PAGE_SIZE));

    // Zero-length buffers are trivially allowed.
    assert!(readable(&map, 0, 0));
    assert!(writable(&map, 0, 0));
}
